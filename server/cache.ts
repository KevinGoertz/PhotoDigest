/**
 * SPDX-License-Identifier: GPL-2.0-only
 * Per-directory SQLite cache (`image_cache.db`) powered by sql.js + sharp.
 * Each photo directory maintains its own self-contained image_cache.db containing:
 *   - file_name, file_size, modified_at
 *   - rating (0-5)
 *   - original dimensions & parsed EXIF/XMP JSON
 *   - thumb_small (360px snapshot grid JPEG BLOB)
 *   - thumb_view (configurable resolution viewer JPEG BLOB, default 1600px)
 */

import fs from 'fs';
import path from 'path';
import sharp from 'sharp';
import initSqlJs, { Database, SqlJsStatic } from 'sql.js';
import { ExifMetadata, readExifMetadata } from './exif.ts';

export const CACHE_DB_FILENAME = 'image_cache.db';
export const SUPPORTED_EXTENSIONS = new Set(['.jpg', '.jpeg', '.png', '.webp']);

const SMALL_THUMB_MAX_EDGE = 360;
const SMALL_THUMB_QUALITY = 78;
const SCHEMA_VERSION = '1';

export interface CachedImageRecord {
  fileName: string;
  fileSize: number;
  modifiedAt: number;
  rating: number;
  width: number;
  height: number;
  dateTaken: string;
  exif: ExifMetadata;
  cacheMaxEdge: number;
  updatedAt: number;
}

export interface DirectoryCacheStats {
  folder: string;
  dbExists: boolean;
  dbSizeBytes: number;
  indexedCount: number;
  diskPhotoCount: number;
  staleCount: number;
  cacheMaxEdge: number | null;
  targetMaxEdge: number;
  lastSyncedAt: number | null;
}

let sqlPromise: Promise<SqlJsStatic> | null = null;

async function getSql(): Promise<SqlJsStatic> {
  if (!sqlPromise) {
    sqlPromise = initSqlJs({
      locateFile: (file: string) => path.resolve(process.cwd(), 'node_modules/sql.js/dist', file),
    });
  }
  return sqlPromise;
}

function ensureSchema(db: Database, directoryLabel: string): void {
  db.run(`
    CREATE TABLE IF NOT EXISTS images (
      file_name TEXT PRIMARY KEY,
      file_size INTEGER NOT NULL,
      modified_at INTEGER NOT NULL,
      rating INTEGER NOT NULL DEFAULT 0,
      width INTEGER NOT NULL DEFAULT 0,
      height INTEGER NOT NULL DEFAULT 0,
      date_taken TEXT DEFAULT '',
      exif_json TEXT DEFAULT '{}',
      thumb_small BLOB,
      thumb_view BLOB,
      cache_max_edge INTEGER NOT NULL DEFAULT 1600,
      updated_at INTEGER NOT NULL
    );
  `);
  db.run(`
    CREATE TABLE IF NOT EXISTS meta (
      key TEXT PRIMARY KEY,
      value TEXT NOT NULL
    );
  `);
  db.run(`INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?)`, [SCHEMA_VERSION]);
  db.run(`INSERT OR REPLACE INTO meta(key, value) VALUES('directory_path', ?)`, [directoryLabel]);
}

async function openDb(dirPath: string, directoryLabel: string): Promise<Database> {
  const SQL = await getSql();
  const dbPath = path.join(dirPath, CACHE_DB_FILENAME);
  let db: Database;

  if (fs.existsSync(dbPath)) {
    try {
      const existing = fs.readFileSync(dbPath);
      db = new SQL.Database(existing);
    } catch {
      db = new SQL.Database();
    }
  } else {
    db = new SQL.Database();
  }

  ensureSchema(db, directoryLabel);
  return db;
}

function saveDbAtomic(dirPath: string, db: Database): void {
  const dbPath = path.join(dirPath, CACHE_DB_FILENAME);
  const tmpPath = path.join(dirPath, `.tmp_${process.pid}_${Date.now()}_${CACHE_DB_FILENAME}`);
  const exported = db.export();
  fs.writeFileSync(tmpPath, Buffer.from(exported));
  fs.renameSync(tmpPath, dbPath);
}

export function listImageFilesOnDisk(dirPath: string): string[] {
  if (!fs.existsSync(dirPath)) return [];
  const entries = fs.readdirSync(dirPath, { withFileTypes: true });
  return entries
    .filter((e) => e.isFile() && !e.name.startsWith('.') && SUPPORTED_EXTENSIONS.has(path.extname(e.name).toLowerCase()))
    .map((e) => e.name)
    .sort((a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' }));
}

async function generateEntryData(
  fullPath: string,
  fileName: string,
  maxEdge: number,
  quality: number
): Promise<{
  fileSize: number;
  modifiedAt: number;
  rating: number;
  width: number;
  height: number;
  dateTaken: string;
  exif: ExifMetadata;
  thumbSmall: Buffer;
  thumbView: Buffer;
}> {
  const stat = fs.statSync(fullPath);
  const exif = readExifMetadata(fullPath);
  const img = sharp(fullPath, { failOn: 'none' }).rotate();
  const meta = await img.metadata();
  const width = meta.width ?? 0;
  const height = meta.height ?? 0;

  const thumbSmall = await img
    .clone()
    .resize({ width: SMALL_THUMB_MAX_EDGE, height: SMALL_THUMB_MAX_EDGE, fit: 'inside', withoutEnlargement: true })
    .jpeg({ quality: SMALL_THUMB_QUALITY, mozjpeg: true })
    .toBuffer();

  const thumbView = await img
    .clone()
    .resize({ width: maxEdge, height: maxEdge, fit: 'inside', withoutEnlargement: true })
    .jpeg({ quality, mozjpeg: true })
    .toBuffer();

  const dateTaken = exif.dateTimeOriginal || new Date(stat.mtimeMs).toISOString();

  return {
    fileSize: stat.size,
    modifiedAt: Math.round(stat.mtimeMs),
    rating: exif.rating,
    width,
    height,
    dateTaken,
    exif,
    thumbSmall,
    thumbView,
  };
}

export async function syncDirectoryCache(
  dirPath: string,
  directoryLabel: string,
  maxEdge: number,
  quality: number,
  forceRebuild = false
): Promise<{ records: CachedImageRecord[]; dbSizeBytes: number; rebuiltCount: number }> {
  const db = await openDb(dirPath, directoryLabel);
  try {
    if (forceRebuild) {
      db.run(`DELETE FROM images`);
    }

    const diskFiles = listImageFilesOnDisk(dirPath);
    const diskSet = new Set(diskFiles);

    // Load existing metadata rows (without blobs for speed)
    const existingMap = new Map<string, { fileSize: number; modifiedAt: number; cacheMaxEdge: number }>();
    const existingRes = db.exec(`SELECT file_name, file_size, modified_at, cache_max_edge FROM images`);
    if (existingRes.length > 0) {
      for (const row of existingRes[0].values) {
        existingMap.set(String(row[0]), {
          fileSize: Number(row[1]),
          modifiedAt: Number(row[2]),
          cacheMaxEdge: Number(row[3]),
        });
      }
    }

    let dirty = forceRebuild;
    let rebuiltCount = 0;

    // Remove stale rows for files that no longer exist on disk
    for (const cachedName of existingMap.keys()) {
      if (!diskSet.has(cachedName)) {
        db.run(`DELETE FROM images WHERE file_name = ?`, [cachedName]);
        dirty = true;
      }
    }

    // Add or refresh missing/changed files or resolution mismatch
    for (const fileName of diskFiles) {
      const fullPath = path.join(dirPath, fileName);
      const stat = fs.statSync(fullPath);
      const mtime = Math.round(stat.mtimeMs);
      const cached = existingMap.get(fileName);
      const needsUpdate =
        forceRebuild ||
        !cached ||
        cached.fileSize !== stat.size ||
        cached.modifiedAt !== mtime ||
        cached.cacheMaxEdge !== maxEdge;

      if (needsUpdate) {
        const entry = await generateEntryData(fullPath, fileName, maxEdge, quality);
        db.run(
          `INSERT OR REPLACE INTO images (
            file_name, file_size, modified_at, rating, width, height,
            date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
          [
            fileName,
            entry.fileSize,
            entry.modifiedAt,
            entry.rating,
            entry.width,
            entry.height,
            entry.dateTaken,
            JSON.stringify(entry.exif),
            new Uint8Array(entry.thumbSmall),
            new Uint8Array(entry.thumbView),
            maxEdge,
            Date.now(),
          ]
        );
        dirty = true;
        rebuiltCount++;
      }
    }

    const dbPath = path.join(dirPath, CACHE_DB_FILENAME);
    if (dirty || !fs.existsSync(dbPath)) {
      db.run(`INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?)`, [String(Date.now())]);
      db.run(`INSERT OR REPLACE INTO meta(key, value) VALUES('target_max_edge', ?)`, [String(maxEdge)]);
      saveDbAtomic(dirPath, db);
    }

    const records: CachedImageRecord[] = [];
    const listRes = db.exec(
      `SELECT file_name, file_size, modified_at, rating, width, height, date_taken, exif_json, cache_max_edge, updated_at
       FROM images ORDER BY file_name COLLATE NOCASE ASC`
    );
    if (listRes.length > 0) {
      for (const row of listRes[0].values) {
        let exif: ExifMetadata = { rating: Number(row[3]), ratingPercent: 0, xmpRating: null, exifRating: null };
        try {
          exif = JSON.parse(String(row[7] || '{}'));
        } catch {
          // keep default
        }
        records.push({
          fileName: String(row[0]),
          fileSize: Number(row[1]),
          modifiedAt: Number(row[2]),
          rating: Number(row[3]),
          width: Number(row[4]),
          height: Number(row[5]),
          dateTaken: String(row[6] || ''),
          exif,
          cacheMaxEdge: Number(row[8]),
          updatedAt: Number(row[9]),
        });
      }
    }

    records.sort((a, b) => a.fileName.localeCompare(b.fileName, undefined, { numeric: true, sensitivity: 'base' }));
    const dbSizeBytes = fs.existsSync(dbPath) ? fs.statSync(dbPath).size : 0;

    return { records, dbSizeBytes, rebuiltCount };
  } finally {
    db.close();
  }
}

export async function getCachedThumbnailBlob(
  dirPath: string,
  directoryLabel: string,
  fileName: string,
  variant: 'small' | 'view',
  maxEdge: number,
  quality: number
): Promise<Buffer | null> {
  const fullPath = path.join(dirPath, fileName);
  if (!fs.existsSync(fullPath)) return null;

  const db = await openDb(dirPath, directoryLabel);
  try {
    const col = variant === 'small' ? 'thumb_small' : 'thumb_view';
    const stmt = db.prepare(`SELECT ${col}, cache_max_edge, file_size, modified_at FROM images WHERE file_name = ?`);
    stmt.bind([fileName]);
    const hasRow = stmt.step();
    const stat = fs.statSync(fullPath);
    const mtime = Math.round(stat.mtimeMs);

    if (hasRow) {
      const row = stmt.get();
      const blob = row[0] as Uint8Array | null;
      const cacheMaxEdge = Number(row[1]);
      const cachedSize = Number(row[2]);
      const cachedMtime = Number(row[3]);
      stmt.free();

      if (blob && blob.length > 0 && cachedSize === stat.size && cachedMtime === mtime && (variant === 'small' || cacheMaxEdge === maxEdge)) {
        return Buffer.from(blob);
      }
    } else {
      stmt.free();
    }

    // Regenerate on miss/staleness
    const entry = await generateEntryData(fullPath, fileName, maxEdge, quality);
    db.run(
      `INSERT OR REPLACE INTO images (
        file_name, file_size, modified_at, rating, width, height,
        date_taken, exif_json, thumb_small, thumb_view, cache_max_edge, updated_at
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      [
        fileName,
        entry.fileSize,
        entry.modifiedAt,
        entry.rating,
        entry.width,
        entry.height,
        entry.dateTaken,
        JSON.stringify(entry.exif),
        new Uint8Array(entry.thumbSmall),
        new Uint8Array(entry.thumbView),
        maxEdge,
        Date.now(),
      ]
    );
    saveDbAtomic(dirPath, db);
    return variant === 'small' ? entry.thumbSmall : entry.thumbView;
  } finally {
    db.close();
  }
}

export async function updateCacheRating(
  dirPath: string,
  directoryLabel: string,
  fileName: string,
  updatedExif: ExifMetadata
): Promise<void> {
  const fullPath = path.join(dirPath, fileName);
  if (!fs.existsSync(fullPath)) return;
  const stat = fs.statSync(fullPath);
  const db = await openDb(dirPath, directoryLabel);
  try {
    db.run(
      `UPDATE images SET rating = ?, exif_json = ?, file_size = ?, modified_at = ?, updated_at = ? WHERE file_name = ?`,
      [updatedExif.rating, JSON.stringify(updatedExif), stat.size, Math.round(stat.mtimeMs), Date.now(), fileName]
    );
    saveDbAtomic(dirPath, db);
  } finally {
    db.close();
  }
}

export async function removeCacheEntry(dirPath: string, directoryLabel: string, fileName: string): Promise<void> {
  const dbPath = path.join(dirPath, CACHE_DB_FILENAME);
  if (!fs.existsSync(dbPath)) return;
  const db = await openDb(dirPath, directoryLabel);
  try {
    db.run(`DELETE FROM images WHERE file_name = ?`, [fileName]);
    db.run(`INSERT OR REPLACE INTO meta(key, value) VALUES('last_synced_at', ?)`, [String(Date.now())]);
    saveDbAtomic(dirPath, db);
  } finally {
    db.close();
  }
}

export async function getDirectoryCacheStats(
  dirPath: string,
  directoryLabel: string,
  targetMaxEdge: number
): Promise<DirectoryCacheStats> {
  const dbPath = path.join(dirPath, CACHE_DB_FILENAME);
  const diskFiles = listImageFilesOnDisk(dirPath);
  if (!fs.existsSync(dbPath)) {
    return {
      folder: directoryLabel,
      dbExists: false,
      dbSizeBytes: 0,
      indexedCount: 0,
      diskPhotoCount: diskFiles.length,
      staleCount: diskFiles.length,
      cacheMaxEdge: null,
      targetMaxEdge,
      lastSyncedAt: null,
    };
  }

  const dbSizeBytes = fs.statSync(dbPath).size;
  const db = await openDb(dirPath, directoryLabel);
  try {
    const existingMap = new Map<string, { fileSize: number; modifiedAt: number; cacheMaxEdge: number }>();
    const res = db.exec(`SELECT file_name, file_size, modified_at, cache_max_edge FROM images`);
    if (res.length > 0) {
      for (const row of res[0].values) {
        existingMap.set(String(row[0]), {
          fileSize: Number(row[1]),
          modifiedAt: Number(row[2]),
          cacheMaxEdge: Number(row[3]),
        });
      }
    }

    let staleCount = 0;
    const diskSet = new Set(diskFiles);
    for (const f of diskFiles) {
      const stat = fs.statSync(path.join(dirPath, f));
      const c = existingMap.get(f);
      if (!c || c.fileSize !== stat.size || c.modifiedAt !== Math.round(stat.mtimeMs) || c.cacheMaxEdge !== targetMaxEdge) {
        staleCount++;
      }
    }
    for (const name of existingMap.keys()) {
      if (!diskSet.has(name)) staleCount++;
    }

    let lastSyncedAt: number | null = null;
    let cacheMaxEdge: number | null = null;
    const metaRes = db.exec(`SELECT key, value FROM meta`);
    if (metaRes.length > 0) {
      for (const row of metaRes[0].values) {
        if (row[0] === 'last_synced_at') lastSyncedAt = Number(row[1]);
        if (row[0] === 'target_max_edge') cacheMaxEdge = Number(row[1]);
      }
    }

    return {
      folder: directoryLabel,
      dbExists: true,
      dbSizeBytes,
      indexedCount: existingMap.size,
      diskPhotoCount: diskFiles.length,
      staleCount,
      cacheMaxEdge,
      targetMaxEdge,
      lastSyncedAt,
    };
  } finally {
    db.close();
  }
}
