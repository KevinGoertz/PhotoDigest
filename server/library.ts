/**
 * SPDX-License-Identifier: GPL-2.0-only
 * Library management service:
 *   - Sample library seeding with genuine JPEG EXIF/XMP metadata
 *   - Path-traversal-safe directory resolution
 *   - Collapsible directory tree with configurable sorting
 *   - Top-level .recycle_bin with manifest.json for instant undelete
 *   - Persistent configuration & LIFO undo stack
 */

import { execFile } from 'child_process';
import fs from 'fs';
import path from 'path';
import { promisify } from 'util';
import sharp from 'sharp';
import {
  CACHE_DB_FILENAME,
  CachedImageRecord,
  DirectoryCacheStats,
  getCachedThumbnailBlob,
  getDirectoryCacheStats,
  listImageFilesOnDisk,
  removeCacheEntry,
  syncDirectoryCache,
  updateCacheRating,
} from './cache.ts';
import { ExifMetadata, readExifMetadata, writeExifMetadata } from './exif.ts';

const execFileAsync = promisify(execFile);

export type DirectorySortOrder = 'name-asc' | 'name-desc' | 'date-desc' | 'date-asc';

export interface AppConfig {
  libraryPath: string;
  viewMaxEdge: number;
  thumbQuality: number;
  dirSortOrder: DirectorySortOrder;
  pythonRenameScriptPath: string;
}

export interface DirectoryNode {
  name: string;
  path: string; // POSIX relative path from library root ('' for root)
  photoCount: number;
  totalPhotoCount: number;
  modifiedAt: number;
  hasCacheDb: boolean;
  hasChildren?: boolean;
  children: DirectoryNode[];
}

export interface RecycleBinEntry {
  recycleId: string;
  storedFileName: string;
  originalFolder: string;
  originalFileName: string;
  previousRating: number;
  deletedAt: number;
  fileSize: number;
}

export interface UndoAction {
  id: string;
  type: 'rate' | 'delete' | 'rename';
  folder: string;
  fileName: string;
  previousRating: number;
  newRating?: number;
  previousName?: string;
  recycleId?: string;
  timestamp: number;
}

const RECYCLE_BIN_DIR = '.recycle_bin';
const MANIFEST_FILE = 'manifest.json';
const CONFIG_FILE = path.resolve(process.cwd(), '.photodigest-config.json');
const UNDO_FILE = path.resolve(process.cwd(), '.photodigest-undo.json');
const DEFAULT_LIBRARY_ROOT = path.resolve(process.cwd(), 'sample-library');
const GENERATED_IMAGES_DIR = path.resolve(process.cwd(), 'src/assets/images');

function defaultConfig(): AppConfig {
  return {
    libraryPath: DEFAULT_LIBRARY_ROOT,
    viewMaxEdge: 1600,
    thumbQuality: 88,
    dirSortOrder: 'name-asc',
    pythonRenameScriptPath: '',
  };
}

export function loadConfig(): AppConfig {
  try {
    if (fs.existsSync(CONFIG_FILE)) {
      const raw = JSON.parse(fs.readFileSync(CONFIG_FILE, 'utf8'));
      return {
        ...defaultConfig(),
        ...raw,
      };
    }
  } catch {
    // fall back to default
  }
  const cfg = defaultConfig();
  saveConfig(cfg);
  return cfg;
}

export function saveConfig(next: AppConfig): AppConfig {
  const sanitized: AppConfig = {
    libraryPath: path.resolve(next.libraryPath || DEFAULT_LIBRARY_ROOT),
    viewMaxEdge: Math.max(640, Math.min(3840, Math.round(Number(next.viewMaxEdge) || 1600))),
    thumbQuality: Math.max(50, Math.min(98, Math.round(Number(next.thumbQuality) || 88))),
    dirSortOrder: ['name-asc', 'name-desc', 'date-desc', 'date-asc'].includes(next.dirSortOrder)
      ? next.dirSortOrder
      : 'name-asc',
    pythonRenameScriptPath: String(next.pythonRenameScriptPath || '').trim(),
  };

  if (!fs.existsSync(sanitized.libraryPath)) {
    throw new Error(`Directory does not exist: ${sanitized.libraryPath}`);
  }
  const stat = fs.statSync(sanitized.libraryPath);
  if (!stat.isDirectory()) {
    throw new Error(`Path is not a directory: ${sanitized.libraryPath}`);
  }

  ensureRecycleBin(sanitized.libraryPath);
  fs.writeFileSync(CONFIG_FILE, JSON.stringify(sanitized, null, 2));
  return sanitized;
}

function ensureRecycleBin(libraryRoot: string): string {
  const binPath = path.join(libraryRoot, RECYCLE_BIN_DIR);
  if (!fs.existsSync(binPath)) {
    fs.mkdirSync(binPath, { recursive: true });
  }
  const manifestPath = path.join(binPath, MANIFEST_FILE);
  if (!fs.existsSync(manifestPath)) {
    fs.writeFileSync(manifestPath, JSON.stringify([], null, 2));
  }
  return binPath;
}

function loadManifest(libraryRoot: string): RecycleBinEntry[] {
  const binPath = ensureRecycleBin(libraryRoot);
  const manifestPath = path.join(binPath, MANIFEST_FILE);
  try {
    const entries = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
    return Array.isArray(entries) ? entries : [];
  } catch {
    return [];
  }
}

function saveManifest(libraryRoot: string, entries: RecycleBinEntry[]): void {
  const binPath = ensureRecycleBin(libraryRoot);
  const manifestPath = path.join(binPath, MANIFEST_FILE);
  const tmpPath = path.join(binPath, `.tmp_${Date.now()}_${MANIFEST_FILE}`);
  fs.writeFileSync(tmpPath, JSON.stringify(entries, null, 2));
  fs.renameSync(tmpPath, manifestPath);
}

export function loadUndoStack(): UndoAction[] {
  try {
    if (fs.existsSync(UNDO_FILE)) {
      const parsed = JSON.parse(fs.readFileSync(UNDO_FILE, 'utf8'));
      return Array.isArray(parsed) ? parsed : [];
    }
  } catch {
    // ignore
  }
  return [];
}

function saveUndoStack(stack: UndoAction[]): void {
  const trimmed = stack.slice(-100);
  fs.writeFileSync(UNDO_FILE, JSON.stringify(trimmed, null, 2));
}

function pushUndoAction(action: Omit<UndoAction, 'id' | 'timestamp'>): UndoAction {
  const stack = loadUndoStack();
  const full: UndoAction = {
    ...action,
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
    timestamp: Date.now(),
  };
  stack.push(full);
  saveUndoStack(stack);
  return full;
}

export function resolveSafeFolder(libraryRoot: string, relativeFolder: string): { absPath: string; relPosix: string } {
  const cleaned = (relativeFolder || '').replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
  if (cleaned.split('/').some((seg) => seg === '..')) {
    throw new Error('Invalid folder path');
  }
  const absPath = path.resolve(libraryRoot, cleaned);
  const rootResolved = path.resolve(libraryRoot);
  if (absPath !== rootResolved && !absPath.startsWith(rootResolved + path.sep)) {
    throw new Error('Folder path escapes library root');
  }
  return { absPath, relPosix: cleaned };
}

export function resolveSafeFile(libraryRoot: string, relativeFolder: string, fileName: string): { absDir: string; absFile: string; relPosix: string } {
  if (!fileName || fileName.includes('/') || fileName.includes('\\') || fileName === '..' || fileName === '.') {
    throw new Error('Invalid file name');
  }
  const { absPath: absDir, relPosix } = resolveSafeFolder(libraryRoot, relativeFolder);
  const absFile = path.resolve(absDir, fileName);
  if (!absFile.startsWith(absDir + path.sep)) {
    throw new Error('File path escapes directory');
  }
  return { absDir, absFile, relPosix };
}

interface SeedSpec {
  sourceFile: string;
  folder: string;
  destName: string;
  rating: number;
  metadata: Partial<ExifMetadata>;
  crop?: { leftRatio: number; topRatio: number; widthRatio: number; heightRatio: number };
  modulate?: { brightness?: number; saturation?: number };
}

export async function ensureSampleLibrarySeeded(): Promise<void> {
  if (!fs.existsSync(DEFAULT_LIBRARY_ROOT)) {
    fs.mkdirSync(DEFAULT_LIBRARY_ROOT, { recursive: true });
  }
  ensureRecycleBin(DEFAULT_LIBRARY_ROOT);

  // Only seed once if there are no year folders yet
  const topEntries = fs.readdirSync(DEFAULT_LIBRARY_ROOT, { withFileTypes: true });
  const hasContent = topEntries.some((e) => e.isDirectory() && e.name !== RECYCLE_BIN_DIR);
  if (hasContent) {
    return;
  }

  const specs: SeedSpec[] = [
    {
      sourceFile: 'sample_coast_sunset_1797896217275.jpg',
      folder: '2025/Pacific Coast',
      destName: 'DSC_0412_sea_stacks_sunset.jpg',
      rating: 5,
      metadata: {
        make: 'Leica Camera AG',
        model: 'Leica Q3',
        lensModel: 'Summilux 28mm f/1.7 ASPH',
        exposureTime: '1/4s',
        fNumber: 8.0,
        iso: 100,
        focalLength: 28,
        dateTimeOriginal: '2025:08:14 19:42:18',
      },
    },
    {
      sourceFile: 'sample_coast_lighthouse_1797896217650.jpg',
      folder: '2025/Pacific Coast',
      destName: 'DSC_0419_basalt_lighthouse.jpg',
      rating: 4,
      metadata: {
        make: 'Leica Camera AG',
        model: 'Leica Q3',
        lensModel: 'Summilux 28mm f/1.7 ASPH',
        exposureTime: '1/250s',
        fNumber: 5.6,
        iso: 200,
        focalLength: 28,
        dateTimeOriginal: '2025:08:15 08:14:03',
      },
    },
    {
      sourceFile: 'sample_coast_sunset_1797896217275.jpg',
      folder: '2025/Pacific Coast',
      destName: 'DSC_0423_sea_stacks_detail.jpg',
      rating: 0,
      crop: { leftRatio: 0.36, topRatio: 0.08, widthRatio: 0.56, heightRatio: 0.72 },
      modulate: { brightness: 1.04, saturation: 0.96 },
      metadata: {
        make: 'Leica Camera AG',
        model: 'Leica Q3',
        lensModel: 'Summilux 28mm f/1.7 ASPH',
        exposureTime: '1/8s',
        fNumber: 8.0,
        iso: 100,
        focalLength: 50,
        dateTimeOriginal: '2025:08:14 19:44:51',
      },
    },
    {
      sourceFile: 'sample_mountain_ridge_1797896218591.jpg',
      folder: '2025/Mountain Trails',
      destName: 'IMG_2088_granite_ridge_dawn.jpg',
      rating: 5,
      metadata: {
        make: 'Fujifilm',
        model: 'GFX100 II',
        lensModel: 'GF 45-100mm f/4 R LM OIS',
        exposureTime: '1/125s',
        fNumber: 9.0,
        iso: 80,
        focalLength: 55,
        dateTimeOriginal: '2025:10:03 06:51:22',
      },
    },
    {
      sourceFile: 'sample_mountain_ridge_1797896218591.jpg',
      folder: '2025/Mountain Trails',
      destName: 'IMG_2094_alpenglow_peaks.jpg',
      rating: 0,
      crop: { leftRatio: 0.25, topRatio: 0.14, widthRatio: 0.62, heightRatio: 0.62 },
      modulate: { brightness: 1.02, saturation: 1.06 },
      metadata: {
        make: 'Fujifilm',
        model: 'GFX100 II',
        lensModel: 'GF 45-100mm f/4 R LM OIS',
        exposureTime: '1/160s',
        fNumber: 8.0,
        iso: 80,
        focalLength: 92,
        dateTimeOriginal: '2025:10:03 06:54:09',
      },
    },
    {
      sourceFile: 'sample_mountain_forest_1797896219220.jpg',
      folder: '2025/Mountain Trails',
      destName: 'IMG_2103_old_growth_trail.jpg',
      rating: 3,
      metadata: {
        make: 'Fujifilm',
        model: 'GFX100 II',
        lensModel: 'GF 32-64mm f/4 R LM WR',
        exposureTime: '1/60s',
        fNumber: 5.6,
        iso: 400,
        focalLength: 35,
        dateTimeOriginal: '2025:10:04 09:27:40',
      },
    },
    {
      sourceFile: 'sample_studio_portrait_1797896218592.jpg',
      folder: '2026/Studio & Architecture',
      destName: 'R5_0811_window_portrait.jpg',
      rating: 4,
      metadata: {
        make: 'Canon',
        model: 'EOS R5',
        lensModel: 'RF 50mm f/1.2L USM',
        exposureTime: '1/320s',
        fNumber: 2.0,
        iso: 250,
        focalLength: 50,
        dateTimeOriginal: '2026:02:19 11:08:15',
      },
    },
    {
      sourceFile: 'sample_urban_architecture_1797896218918.jpg',
      folder: '2026/Studio & Architecture',
      destName: 'R5_0824_museum_courtyard.jpg',
      rating: 0,
      metadata: {
        make: 'Canon',
        model: 'EOS R5',
        lensModel: 'RF 24-70mm f/2.8L IS USM',
        exposureTime: '1/500s',
        fNumber: 7.1,
        iso: 100,
        focalLength: 28,
        dateTimeOriginal: '2026:03:07 15:22:48',
      },
    },
    {
      sourceFile: 'sample_urban_architecture_1797896218918.jpg',
      folder: '2026/Studio & Architecture',
      destName: 'R5_0829_courtyard_shadows.jpg',
      rating: 2,
      crop: { leftRatio: 0.24, topRatio: 0.16, widthRatio: 0.68, heightRatio: 0.68 },
      modulate: { brightness: 0.96, saturation: 0.85 },
      metadata: {
        make: 'Canon',
        model: 'EOS R5',
        lensModel: 'RF 24-70mm f/2.8L IS USM',
        exposureTime: '1/640s',
        fNumber: 8.0,
        iso: 100,
        focalLength: 50,
        dateTimeOriginal: '2026:03:07 15:29:11',
      },
    },
  ];

  for (const spec of specs) {
    const srcPath = path.join(GENERATED_IMAGES_DIR, spec.sourceFile);
    if (!fs.existsSync(srcPath)) continue;

    const targetDir = path.join(DEFAULT_LIBRARY_ROOT, spec.folder);
    fs.mkdirSync(targetDir, { recursive: true });
    const destPath = path.join(targetDir, spec.destName);

    let pipeline = sharp(srcPath);
    if (spec.crop) {
      const meta = await pipeline.metadata();
      const w = meta.width ?? 1000;
      const h = meta.height ?? 1000;
      pipeline = pipeline.extract({
        left: Math.round(w * spec.crop.leftRatio),
        top: Math.round(h * spec.crop.topRatio),
        width: Math.max(100, Math.round(w * spec.crop.widthRatio)),
        height: Math.max(100, Math.round(h * spec.crop.heightRatio)),
      });
    }
    if (spec.modulate) {
      pipeline = pipeline.modulate(spec.modulate);
    }

    await pipeline.jpeg({ quality: 92, mozjpeg: true }).toFile(destPath);
    writeExifMetadata(destPath, spec.rating, spec.metadata);
  }

  // Empty folder to showcase empty state cleanly
  fs.mkdirSync(path.join(DEFAULT_LIBRARY_ROOT, '2026/Inbox'), { recursive: true });

  // Pre-build initial per-directory image_cache.db files
  const cfg = loadConfig();
  for (const folder of ['2025/Pacific Coast', '2025/Mountain Trails', '2026/Studio & Architecture', '2026/Inbox']) {
    const dirPath = path.join(DEFAULT_LIBRARY_ROOT, folder);
    if (fs.existsSync(dirPath)) {
      await syncDirectoryCache(dirPath, folder, cfg.viewMaxEdge, cfg.thumbQuality);
    }
  }
}

function sortDirectoryNodes(nodes: DirectoryNode[], sortOrder: DirectorySortOrder): DirectoryNode[] {
  const sorted = [...nodes].sort((a, b) => {
    switch (sortOrder) {
      case 'name-desc':
        return b.name.localeCompare(a.name, undefined, { numeric: true, sensitivity: 'base' });
      case 'date-desc':
        return b.modifiedAt - a.modifiedAt;
      case 'date-asc':
        return a.modifiedAt - b.modifiedAt;
      case 'name-asc':
      default:
        return a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
    }
  });
  for (const node of sorted) {
    node.children = sortDirectoryNodes(node.children, sortOrder);
  }
  return sorted;
}

function walkDirectoryTree(absDir: string, relPosix: string, sortOrder: DirectorySortOrder): DirectoryNode {
  const stat = fs.statSync(absDir);
  const photoCount = listImageFilesOnDisk(absDir).length;
  const hasCacheDb = fs.existsSync(path.join(absDir, CACHE_DB_FILENAME));
  const entries = fs.readdirSync(absDir, { withFileTypes: true });
  const children: DirectoryNode[] = [];

  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    if (entry.name.startsWith('.') || entry.name === RECYCLE_BIN_DIR) continue;
    const childRel = relPosix ? `${relPosix}/${entry.name}` : entry.name;
    children.push(walkDirectoryTree(path.join(absDir, entry.name), childRel, sortOrder));
  }

  const sortedChildren = sortDirectoryNodes(children, sortOrder);
  const totalPhotoCount = photoCount + sortedChildren.reduce((sum, c) => sum + c.totalPhotoCount, 0);
  const name = relPosix ? path.posix.basename(relPosix) : path.basename(absDir);

  return {
    name,
    path: relPosix,
    photoCount,
    totalPhotoCount,
    modifiedAt: Math.round(stat.mtimeMs),
    hasCacheDb,
    hasChildren: sortedChildren.length > 0,
    children: sortedChildren,
  };
}

export function getFolderChildren(relativeFolder: string, sortOverride?: DirectorySortOrder): DirectoryNode[] {
  const cfg = loadConfig();
  const sortOrder = sortOverride || cfg.dirSortOrder;
  const { absPath, relPosix } = resolveSafeFolder(cfg.libraryPath, relativeFolder);
  if (!fs.existsSync(absPath) || !fs.statSync(absPath).isDirectory()) {
    throw new Error(`Folder not found: ${relativeFolder}`);
  }
  const node = walkDirectoryTree(absPath, relPosix, sortOrder);
  return node.children;
}

export function getDirectoryTree(sortOverride?: DirectorySortOrder): {
  root: DirectoryNode;
  recycleBinCount: number;
  libraryPath: string;
} {
  const cfg = loadConfig();
  const sortOrder = sortOverride || cfg.dirSortOrder;
  const root = walkDirectoryTree(cfg.libraryPath, '', sortOrder);
  const recycleBinCount = loadManifest(cfg.libraryPath).length;
  return {
    root,
    recycleBinCount,
    libraryPath: cfg.libraryPath,
  };
}

function parseRatingFilter(raw: string): Set<number> | null {
  const cleaned = String(raw || '').trim().toLowerCase();
  if (!cleaned || cleaned === 'all') return null;
  const set = new Set<number>();
  for (const token of cleaned.split(',').map((t) => t.trim()).filter(Boolean)) {
    if (token === 'all') return null;
    if (token === 'unrated' || token === '0') {
      set.add(0);
    } else if (/^[1-5]$/.test(token)) {
      set.add(Number(token));
    }
  }
  if (set.size === 6) return null;
  return set;
}

export async function getFolderPhotos(
  relativeFolder: string,
  ratingFilter: string = 'all'
): Promise<{
  folder: string;
  photos: CachedImageRecord[];
  totalInFolder: number;
  dbSizeBytes: number;
  rebuiltCount: number;
  cacheMaxEdge: number;
  ratingCounts: number[];
}> {
  const cfg = loadConfig();
  const { absPath, relPosix } = resolveSafeFolder(cfg.libraryPath, relativeFolder);
  if (!fs.existsSync(absPath) || !fs.statSync(absPath).isDirectory()) {
    throw new Error(`Folder not found: ${relativeFolder}`);
  }

  const { records, dbSizeBytes, rebuiltCount } = await syncDirectoryCache(
    absPath,
    relPosix || '/',
    cfg.viewMaxEdge,
    cfg.thumbQuality
  );

  const ratingCounts = [0, 0, 0, 0, 0, 0];
  for (const r of records) {
    const bucket = Math.max(0, Math.min(5, Math.round(r.rating)));
    ratingCounts[bucket] += 1;
  }

  const filterSet = parseRatingFilter(ratingFilter);
  const filtered = filterSet === null ? records : records.filter((r) => filterSet.has(r.rating));

  return {
    folder: relPosix,
    photos: filtered,
    totalInFolder: records.length,
    dbSizeBytes,
    rebuiltCount,
    cacheMaxEdge: cfg.viewMaxEdge,
    ratingCounts,
  };
}

export async function getPhotoBinary(
  relativeFolder: string,
  fileName: string,
  variant: 'small' | 'view' | 'original'
): Promise<{ buffer: Buffer; mimeType: string }> {
  const cfg = loadConfig();
  const { absDir, absFile, relPosix } = resolveSafeFile(cfg.libraryPath, relativeFolder, fileName);
  if (!fs.existsSync(absFile)) {
    throw new Error(`File not found: ${fileName}`);
  }

  if (variant === 'original') {
    const ext = path.extname(fileName).toLowerCase();
    const mimeType = ext === '.png' ? 'image/png' : ext === '.webp' ? 'image/webp' : 'image/jpeg';
    return { buffer: fs.readFileSync(absFile), mimeType };
  }

  const blob = await getCachedThumbnailBlob(
    absDir,
    relPosix || '/',
    fileName,
    variant,
    cfg.viewMaxEdge,
    cfg.thumbQuality
  );
  if (!blob) {
    throw new Error(`Failed to load cached preview for ${fileName}`);
  }
  return { buffer: blob, mimeType: 'image/jpeg' };
}

export async function ratePhoto(
  relativeFolder: string,
  fileName: string,
  rating: number
): Promise<{ exif: ExifMetadata; previousRating: number; undoAction: UndoAction }> {
  const cfg = loadConfig();
  const { absDir, absFile, relPosix } = resolveSafeFile(cfg.libraryPath, relativeFolder, fileName);
  if (!fs.existsSync(absFile)) {
    throw new Error(`File not found: ${fileName}`);
  }

  const before = readExifMetadata(absFile);
  const clamped = Math.max(0, Math.min(5, Math.round(rating)));
  const updated = writeExifMetadata(absFile, clamped);
  await updateCacheRating(absDir, relPosix || '/', fileName, updated);

  const undoAction = pushUndoAction({
    type: 'rate',
    folder: relPosix,
    fileName,
    previousRating: before.rating,
    newRating: clamped,
  });

  return {
    exif: updated,
    previousRating: before.rating,
    undoAction,
  };
}

export async function bulkRatePhotos(
  relativeFolder: string,
  ratingFilter: string,
  rating: number
): Promise<{ updatedCount: number; failedCount: number; rating: number }> {
  const cfg = loadConfig();
  const { absPath, relPosix } = resolveSafeFolder(cfg.libraryPath, relativeFolder);
  if (!fs.existsSync(absPath) || !fs.statSync(absPath).isDirectory()) {
    throw new Error(`Folder not found: ${relativeFolder}`);
  }
  const clamped = Math.max(0, Math.min(5, Math.round(rating)));
  const filterSet = parseRatingFilter(ratingFilter);
  const { records } = await syncDirectoryCache(absPath, relPosix || '/', cfg.viewMaxEdge, cfg.thumbQuality);

  let updatedCount = 0;
  let failedCount = 0;
  for (const rec of records) {
    if (filterSet !== null && !filterSet.has(rec.rating)) continue;
    const absFile = path.join(absPath, rec.fileName);
    try {
      const updated = writeExifMetadata(absFile, clamped);
      await updateCacheRating(absPath, relPosix || '/', rec.fileName, updated);
      updatedCount++;
    } catch {
      failedCount++;
    }
  }
  return { updatedCount, failedCount, rating: clamped };
}

export async function renamePhoto(
  relativeFolder: string,
  fileName: string,
  newFileName: string
): Promise<{ record: CachedImageRecord; previousName: string; undoAction: UndoAction }> {
  const cfg = loadConfig();
  const { absDir, absFile, relPosix } = resolveSafeFile(cfg.libraryPath, relativeFolder, fileName);
  const trimmed = newFileName.trim();
  if (!trimmed || trimmed.includes('/') || trimmed.includes('\\') || trimmed.startsWith('.')) {
    throw new Error('Invalid file name');
  }
  const ext = path.extname(trimmed).toLowerCase();
  if (!['.jpg', '.jpeg', '.png', '.webp'].includes(ext)) {
    throw new Error('File name must keep a supported extension (.jpg, .png, or .webp)');
  }
  if (!fs.existsSync(absFile)) {
    throw new Error(`File not found: ${fileName}`);
  }
  const dest = path.join(absDir, trimmed);
  if (trimmed.toLowerCase() !== fileName.toLowerCase() && fs.existsSync(dest)) {
    throw new Error(`Another photo already uses the name '${trimmed}'`);
  }
  fs.renameSync(absFile, dest);
  await removeCacheEntry(absDir, relPosix || '/', fileName);
  const { records } = await syncDirectoryCache(absDir, relPosix || '/', cfg.viewMaxEdge, cfg.thumbQuality);
  const record = records.find((r) => r.fileName === trimmed);
  if (!record) {
    throw new Error('Renamed photo could not be indexed');
  }
  const undoAction = pushUndoAction({
    type: 'rename',
    folder: relPosix,
    fileName: trimmed,
    previousRating: record.rating,
    previousName: fileName,
  });
  return { record, previousName: fileName, undoAction };
}

export async function applyPendingChanges(
  relativeFolder: string
): Promise<{ ratingsApplied: number; renamesApplied: number; deletesApplied: number; failedCount: number; errors: string[] }> {
  const cfg = loadConfig();
  const { absPath, relPosix } = resolveSafeFolder(cfg.libraryPath, relativeFolder);
  if (!fs.existsSync(absPath) || !fs.statSync(absPath).isDirectory()) {
    throw new Error(`Folder not found: ${relativeFolder}`);
  }
  await syncDirectoryCache(absPath, relPosix || '/', cfg.viewMaxEdge, cfg.thumbQuality);
  return { ratingsApplied: 0, renamesApplied: 0, deletesApplied: 0, failedCount: 0, errors: [] };
}

export async function runPythonBulkRename(
  scope: 'folder' | 'library',
  relativeFolder: string = ''
): Promise<{
  scope: 'folder' | 'library';
  targetPath: string;
  stdout: string;
  foldersReconciled: number;
  rowsPruned: number;
}> {
  const cfg = loadConfig();
  const scriptPath = cfg.pythonRenameScriptPath.trim();
  if (!scriptPath) {
    throw new Error('No Python bulk-rename script path configured yet. Set it inside the Rename dialog or Settings.');
  }
  const resolvedScript = path.resolve(scriptPath);
  if (!fs.existsSync(resolvedScript) || !fs.statSync(resolvedScript).isFile()) {
    throw new Error(`Python script not found: ${scriptPath}`);
  }
  if (path.extname(resolvedScript).toLowerCase() !== '.py') {
    throw new Error('Configured bulk-rename script must be a .py file.');
  }

  const isLibrary = scope === 'library';
  const { absPath: targetDir, relPosix } = isLibrary
    ? { absPath: cfg.libraryPath, relPosix: '' }
    : resolveSafeFolder(cfg.libraryPath, relativeFolder);

  if (!fs.existsSync(targetDir) || !fs.statSync(targetDir).isDirectory()) {
    throw new Error(`Target directory not found: ${targetDir}`);
  }

  let stdout = '';
  let lastErr: unknown = null;
  for (const bin of ['python3', 'python', 'py']) {
    try {
      const res = await execFileAsync(bin, [resolvedScript, targetDir], { timeout: 300_000 });
      stdout = res.stdout || '';
      lastErr = null;
      break;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (code === 'ENOENT') {
        lastErr = err;
        continue;
      }
      const stderr = (err as { stderr?: string })?.stderr?.trim();
      throw new Error(stderr || (err instanceof Error ? err.message : 'Rename script failed'));
    }
  }
  if (lastErr) {
    throw new Error('Python interpreter not found (tried python3, python, and py).');
  }

  let foldersReconciled = 0;
  const reconcile = async (absDir: string, rel: string): Promise<void> => {
    if (fs.existsSync(path.join(absDir, CACHE_DB_FILENAME))) {
      foldersReconciled++;
      await syncDirectoryCache(absDir, rel || '/', cfg.viewMaxEdge, cfg.thumbQuality);
    }
    if (!isLibrary) return;
    for (const entry of fs.readdirSync(absDir, { withFileTypes: true })) {
      if (!entry.isDirectory() || entry.name.startsWith('.') || entry.name === RECYCLE_BIN_DIR) continue;
      const childRel = rel ? `${rel}/${entry.name}` : entry.name;
      await reconcile(path.join(absDir, entry.name), childRel);
    }
  };
  await reconcile(targetDir, relPosix);

  return {
    scope: isLibrary ? 'library' : 'folder',
    targetPath: targetDir,
    stdout,
    foldersReconciled,
    rowsPruned: 0,
  };
}

export async function deletePhotoToRecycleBin(
  relativeFolder: string,
  fileName: string
): Promise<{ entry: RecycleBinEntry; undoAction: UndoAction }> {
  const cfg = loadConfig();
  const { absDir, absFile, relPosix } = resolveSafeFile(cfg.libraryPath, relativeFolder, fileName);
  if (!fs.existsSync(absFile)) {
    throw new Error(`File not found: ${fileName}`);
  }

  const stat = fs.statSync(absFile);
  const before = readExifMetadata(absFile);
  const binPath = ensureRecycleBin(cfg.libraryPath);
  const recycleId = `${Date.now()}_${Math.random().toString(36).slice(2, 7)}`;
  const storedFileName = `${recycleId}__${fileName}`;
  const destPath = path.join(binPath, storedFileName);

  // Atomic same-volume move
  fs.renameSync(absFile, destPath);
  await removeCacheEntry(absDir, relPosix || '/', fileName);

  const entry: RecycleBinEntry = {
    recycleId,
    storedFileName,
    originalFolder: relPosix,
    originalFileName: fileName,
    previousRating: before.rating,
    deletedAt: Date.now(),
    fileSize: stat.size,
  };

  const manifest = loadManifest(cfg.libraryPath);
  manifest.unshift(entry);
  saveManifest(cfg.libraryPath, manifest);

  const undoAction = pushUndoAction({
    type: 'delete',
    folder: relPosix,
    fileName,
    previousRating: before.rating,
    recycleId,
  });

  return { entry, undoAction };
}

export async function restoreFromRecycleBin(recycleId: string): Promise<{ folder: string; fileName: string }> {
  const cfg = loadConfig();
  const binPath = ensureRecycleBin(cfg.libraryPath);
  const manifest = loadManifest(cfg.libraryPath);
  const idx = manifest.findIndex((m) => m.recycleId === recycleId);
  if (idx === -1) {
    throw new Error('Recycle bin entry not found');
  }

  const entry = manifest[idx];
  const srcPath = path.join(binPath, entry.storedFileName);
  if (!fs.existsSync(srcPath)) {
    manifest.splice(idx, 1);
    saveManifest(cfg.libraryPath, manifest);
    throw new Error('Deleted file is missing from .recycle_bin');
  }

  const { absPath: targetDir, relPosix } = resolveSafeFolder(cfg.libraryPath, entry.originalFolder);
  fs.mkdirSync(targetDir, { recursive: true });

  let restoredName = entry.originalFileName;
  let destPath = path.join(targetDir, restoredName);
  if (fs.existsSync(destPath)) {
    const ext = path.extname(restoredName);
    const base = path.basename(restoredName, ext);
    restoredName = `${base}_restored_${Date.now().toString().slice(-4)}${ext}`;
    destPath = path.join(targetDir, restoredName);
  }

  fs.renameSync(srcPath, destPath);
  manifest.splice(idx, 1);
  saveManifest(cfg.libraryPath, manifest);

  // Re-index into image_cache.db immediately
  await syncDirectoryCache(targetDir, relPosix || '/', cfg.viewMaxEdge, cfg.thumbQuality);

  return { folder: relPosix, fileName: restoredName };
}

export function listRecycleBin(): RecycleBinEntry[] {
  const cfg = loadConfig();
  const binPath = ensureRecycleBin(cfg.libraryPath);
  return loadManifest(cfg.libraryPath).filter((e) => fs.existsSync(path.join(binPath, e.storedFileName)));
}

export async function getRecycleBinImage(recycleId: string): Promise<{ buffer: Buffer; mimeType: string }> {
  const cfg = loadConfig();
  const binPath = ensureRecycleBin(cfg.libraryPath);
  const entry = loadManifest(cfg.libraryPath).find((e) => e.recycleId === recycleId);
  if (!entry) throw new Error('Recycle bin entry not found');
  const fullPath = path.join(binPath, entry.storedFileName);
  if (!fs.existsSync(fullPath)) throw new Error('Recycle bin file missing');

  const thumb = await sharp(fullPath, { failOn: 'none' })
    .rotate()
    .resize({ width: 360, height: 360, fit: 'inside', withoutEnlargement: true })
    .jpeg({ quality: 78 })
    .toBuffer();
  return { buffer: thumb, mimeType: 'image/jpeg' };
}

export function deleteRecycleBinItemPermanently(recycleId: string): void {
  const cfg = loadConfig();
  const binPath = ensureRecycleBin(cfg.libraryPath);
  const manifest = loadManifest(cfg.libraryPath);
  const idx = manifest.findIndex((e) => e.recycleId === recycleId);
  if (idx === -1) return;
  const entry = manifest[idx];
  const fullPath = path.join(binPath, entry.storedFileName);
  if (fs.existsSync(fullPath)) {
    fs.unlinkSync(fullPath);
  }
  manifest.splice(idx, 1);
  saveManifest(cfg.libraryPath, manifest);
}

export function emptyRecycleBin(): number {
  const cfg = loadConfig();
  const binPath = ensureRecycleBin(cfg.libraryPath);
  const manifest = loadManifest(cfg.libraryPath);
  let deleted = 0;
  for (const entry of manifest) {
    const fullPath = path.join(binPath, entry.storedFileName);
    if (fs.existsSync(fullPath)) {
      fs.unlinkSync(fullPath);
      deleted++;
    }
  }
  saveManifest(cfg.libraryPath, []);

  // Remove delete entries from undo stack so Backspace won't reference purged items
  const remainingUndo = loadUndoStack().filter((a) => a.type !== 'delete');
  saveUndoStack(remainingUndo);

  return deleted;
}

export async function undoLastAction(): Promise<{
  action: UndoAction;
  folder: string;
  fileName: string;
  restoredRating?: number;
} | null> {
  const stack = loadUndoStack();
  if (stack.length === 0) return null;

  const action = stack.pop()!;
  saveUndoStack(stack);
  const cfg = loadConfig();

  if (action.type === 'rate') {
    const { absDir, absFile, relPosix } = resolveSafeFile(cfg.libraryPath, action.folder, action.fileName);
    if (!fs.existsSync(absFile)) {
      throw new Error(`Cannot revert rating: ${action.fileName} no longer exists`);
    }
    const revertedExif = writeExifMetadata(absFile, action.previousRating);
    await updateCacheRating(absDir, relPosix || '/', action.fileName, revertedExif);
    return {
      action,
      folder: relPosix,
      fileName: action.fileName,
      restoredRating: action.previousRating,
    };
  } else {
    if (!action.recycleId) {
      throw new Error('Missing recycle bin reference for undelete');
    }
    const restored = await restoreFromRecycleBin(action.recycleId);
    return {
      action,
      folder: restored.folder,
      fileName: restored.fileName,
      restoredRating: action.previousRating,
    };
  }
}

export async function getCacheStats(relativeFolder?: string): Promise<DirectoryCacheStats[]> {
  const cfg = loadConfig();
  if (relativeFolder !== undefined) {
    const { absPath, relPosix } = resolveSafeFolder(cfg.libraryPath, relativeFolder);
    return [await getDirectoryCacheStats(absPath, relPosix || '/', cfg.viewMaxEdge)];
  }

  const results: DirectoryCacheStats[] = [];
  const collect = async (absDir: string, relPosix: string): Promise<void> => {
    const photos = listImageFilesOnDisk(absDir);
    const hasDb = fs.existsSync(path.join(absDir, CACHE_DB_FILENAME));
    if (photos.length > 0 || hasDb) {
      results.push(await getDirectoryCacheStats(absDir, relPosix || '/', cfg.viewMaxEdge));
    }
    for (const entry of fs.readdirSync(absDir, { withFileTypes: true })) {
      if (!entry.isDirectory() || entry.name.startsWith('.') || entry.name === RECYCLE_BIN_DIR) continue;
      const childRel = relPosix ? `${relPosix}/${entry.name}` : entry.name;
      await collect(path.join(absDir, entry.name), childRel);
    }
  };
  await collect(cfg.libraryPath, '');
  return results;
}

export async function rebuildCache(relativeFolder?: string): Promise<{ foldersRebuilt: number; photosRebuilt: number }> {
  const cfg = loadConfig();
  if (relativeFolder !== undefined) {
    const { absPath, relPosix } = resolveSafeFolder(cfg.libraryPath, relativeFolder);
    const res = await syncDirectoryCache(absPath, relPosix || '/', cfg.viewMaxEdge, cfg.thumbQuality, true);
    return { foldersRebuilt: 1, photosRebuilt: res.rebuiltCount };
  }

  let foldersRebuilt = 0;
  let photosRebuilt = 0;
  const walk = async (absDir: string, relPosix: string): Promise<void> => {
    const photos = listImageFilesOnDisk(absDir);
    if (photos.length > 0 || fs.existsSync(path.join(absDir, CACHE_DB_FILENAME))) {
      const res = await syncDirectoryCache(absDir, relPosix || '/', cfg.viewMaxEdge, cfg.thumbQuality, true);
      foldersRebuilt++;
      photosRebuilt += res.rebuiltCount;
    }
    for (const entry of fs.readdirSync(absDir, { withFileTypes: true })) {
      if (!entry.isDirectory() || entry.name.startsWith('.') || entry.name === RECYCLE_BIN_DIR) continue;
      const childRel = relPosix ? `${relPosix}/${entry.name}` : entry.name;
      await walk(path.join(absDir, entry.name), childRel);
    }
  };
  await walk(cfg.libraryPath, '');
  return { foldersRebuilt, photosRebuilt };
}

export function getRepositoryFileSummary(): Array<{ path: string; description: string; exists: boolean; preview: string }> {
  const files = [
    { path: 'LICENSE', description: 'GNU General Public License Version 2 (GPLv2)' },
    { path: 'README.md', description: 'Project overview, shortcuts, Windows build & EXIF compatibility' },
    { path: 'CONTRIBUTING.md', description: 'Contributor guide, architecture notes & PR checklist' },
    { path: 'src-tauri/tauri.conf.json', description: 'Tauri 2 Windows NSIS / MSI installer configuration' },
    { path: 'src-tauri/src/commands.rs', description: 'Native Rust backend (binary photodigest.cache, staged edits + Apply Changes, EXIF/XMP, Recycle Bin)' },
  ];

  return files.map((f) => {
    const full = path.resolve(process.cwd(), f.path);
    const exists = fs.existsSync(full);
    let preview = '';
    if (exists) {
      preview = fs.readFileSync(full, 'utf8').slice(0, 600);
    }
    return { ...f, exists, preview };
  });
}
