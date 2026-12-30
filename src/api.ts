import {
  AppConfig,
  ApplyChangesResult,
  ApplyProgress,
  BackgroundScanStatus,
  BulkRateResult,
  CachedImageRecord,
  DirectoryCacheStats,
  DirectoryNode,
  DirectorySortOrder,
  ExifMetadata,
  FolderPhotosResult,
  PerfLogInfo,
  RatingFilter,
  RecycleBinEntry,
  RenamePhotoResult,
  RenameResult,
  RepoFileInfo,
  UndoAction,
} from './types';

interface TauriInternals {
  invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: TauriInternals;
  }
}

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
}

function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return window.__TAURI_INTERNALS__!.invoke<T>(cmd, args);
}

export interface ImageWithMeta {
  src: string;
  meta?: CachedImageRecord;
}

class ImageLoadCancelledError extends Error {
  constructor() {
    super('Image load cancelled');
    this.name = 'ImageLoadCancelledError';
  }
}

export function isImageLoadCancelled(err: unknown): boolean {
  return err instanceof ImageLoadCancelledError || (err instanceof Error && err.name === 'ImageLoadCancelledError');
}

export type ImageLoadPriority = 'active' | 'preload' | 'grid';

// In-memory cache for instant arrow navigation inside Tauri desktop builds.
// Bounded by both entry count and approximate string size so uncached 15MB JPEGs don't bloat RAM.
const dataUrlCache = new Map<string, ImageWithMeta>();
const MAX_CACHE_ENTRIES = 64;
const MAX_CACHE_CHARS = 180_000_000;
let cacheTotalChars = 0;

// Separate concurrency lanes so background grid thumbnails or preloads NEVER block the photo on screen
const MAX_CONCURRENT_VIEWER_LOADS = 2;
const MAX_CONCURRENT_BG_LOADS = 3;
let activeViewerLoads = 0;
let activeBgLoads = 0;
interface QueuedLoad {
  run: () => void;
  cancel: () => void;
}
const viewerLoadQueue: QueuedLoad[] = [];
const bgLoadQueue: QueuedLoad[] = [];
const inFlightLoads = new Map<string, Promise<ImageWithMeta>>();

function pumpQueues(): void {
  while (activeViewerLoads < MAX_CONCURRENT_VIEWER_LOADS && viewerLoadQueue.length > 0) {
    const next = viewerLoadQueue.shift()!;
    activeViewerLoads++;
    next.run();
  }
  while (activeBgLoads < MAX_CONCURRENT_BG_LOADS && bgLoadQueue.length > 0) {
    const next = bgLoadQueue.shift()!;
    activeBgLoads++;
    next.run();
  }
}

function enqueueImageLoad(
  priority: ImageLoadPriority,
  task: () => Promise<ImageWithMeta>
): Promise<ImageWithMeta> {
  const isViewer = priority === 'active';
  return new Promise((resolve, reject) => {
    const item: QueuedLoad = {
      run: () => {
        task()
          .then(resolve, reject)
          .finally(() => {
            if (isViewer) {
              activeViewerLoads--;
            } else {
              activeBgLoads--;
            }
            pumpQueues();
          });
      },
      cancel: () => reject(new ImageLoadCancelledError()),
    };
    if (isViewer) {
      viewerLoadQueue.unshift(item);
    } else if (priority === 'preload') {
      bgLoadQueue.unshift(item);
    } else {
      bgLoadQueue.push(item);
    }
    pumpQueues();
  });
}

function cacheImageEntry(key: string, value: ImageWithMeta): ImageWithMeta {
  const prev = dataUrlCache.get(key);
  if (prev) {
    cacheTotalChars -= prev.src.length;
    dataUrlCache.delete(key);
  }
  dataUrlCache.set(key, value);
  cacheTotalChars += value.src.length;
  while (dataUrlCache.size > MAX_CACHE_ENTRIES || (dataUrlCache.size > 4 && cacheTotalChars > MAX_CACHE_CHARS)) {
    const oldestKey = dataUrlCache.keys().next().value;
    if (oldestKey === undefined) break;
    const oldestVal = dataUrlCache.get(oldestKey);
    if (oldestVal) cacheTotalChars -= oldestVal.src.length;
    dataUrlCache.delete(oldestKey);
  }
  return value;
}

// Lightweight set of already-decoded binary image URLs (strings only, zero pixel bytes in JS heap).
const loadedImageUrls = new Set<string>();
const MAX_LOADED_URLS = 1500;

export function markImageUrlLoaded(url: string): void {
  if (!url) return;
  if (loadedImageUrls.has(url)) {
    loadedImageUrls.delete(url);
  }
  loadedImageUrls.add(url);
  if (loadedImageUrls.size > MAX_LOADED_URLS) {
    const oldest = loadedImageUrls.values().next().value;
    if (oldest !== undefined) loadedImageUrls.delete(oldest);
  }
}

export function isImageUrlLoaded(url: string): boolean {
  return Boolean(url) && loadedImageUrls.has(url);
}

function getPdimgBaseUrl(): string {
  if (typeof navigator !== 'undefined' && /Win/i.test(navigator.userAgent || '')) {
    return 'http://pdimg.localhost';
  }
  return 'pdimg://localhost';
}

export function clearImageDataCache(): void {
  dataUrlCache.clear();
  cacheTotalChars = 0;
  loadedImageUrls.clear();
  while (viewerLoadQueue.length > 0) {
    viewerLoadQueue.shift()!.cancel();
  }
  while (bgLoadQueue.length > 0) {
    bgLoadQueue.shift()!.cancel();
  }
  inFlightLoads.clear();
}

async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    headers: { 'Content-Type': 'application/json' },
    ...init,
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(data?.error || `Request failed (${res.status})`);
  }
  return data as T;
}

export const api = {
  getConfig(): Promise<AppConfig> {
    if (isTauriRuntime()) return tauriInvoke('get_config');
    return requestJson('/api/config');
  },

  saveConfig(config: AppConfig): Promise<AppConfig> {
    if (isTauriRuntime()) return tauriInvoke('save_config', { config });
    return requestJson('/api/config', {
      method: 'PUT',
      body: JSON.stringify(config),
    });
  },

  pickLibraryFolder(): Promise<string | null> {
    if (isTauriRuntime()) return tauriInvoke('pick_library_folder');
    return Promise.resolve(null);
  },

  getTree(sort?: DirectorySortOrder): Promise<{
    root: DirectoryNode;
    recycleBinCount: number;
    libraryPath: string;
  }> {
    if (isTauriRuntime()) return tauriInvoke('list_tree', { sort: sort ?? null });
    const q = sort ? `?sort=${encodeURIComponent(sort)}` : '';
    return requestJson(`/api/tree${q}`);
  },

  getFolderChildren(folder: string, sort?: DirectorySortOrder): Promise<DirectoryNode[]> {
    if (isTauriRuntime()) return tauriInvoke('list_folder_children', { folder, sort: sort ?? null });
    const q = new URLSearchParams({ folder });
    if (sort) q.set('sort', sort);
    return requestJson(`/api/tree/children?${q.toString()}`).then((r: unknown) => {
      const data = r as { children: DirectoryNode[] };
      return data.children;
    });
  },

  getFolderPhotos(
    folder: string,
    rating: RatingFilter
  ): Promise<FolderPhotosResult> {
    if (isTauriRuntime()) return tauriInvoke('list_folder_photos', { folder, rating });
    const q = new URLSearchParams({ folder, rating });
    return requestJson(`/api/folder/photos?${q.toString()}`);
  },

  getImageUrl(folder: string, fileName: string, variant: 'small' | 'view' | 'original', cacheKey?: number): string {
    const q = new URLSearchParams({
      folder,
      file: fileName,
      variant,
    });
    if (cacheKey !== undefined) {
      q.set('v', String(cacheKey));
    }
    return `/api/photo/image?${q.toString()}`;
  },

  getBinaryImageUrl(
    folder: string,
    fileName: string,
    variant: 'small' | 'view' | 'original',
    cacheKey?: number,
    fileSize?: number,
    modifiedAt?: number
  ): string {
    const q = new URLSearchParams({
      folder,
      file: fileName,
      variant,
    });
    if (cacheKey !== undefined) {
      q.set('v', String(cacheKey));
    }
    if (fileSize !== undefined && fileSize > 0 && modifiedAt !== undefined && modifiedAt > 0) {
      q.set('s', String(fileSize));
      q.set('m', String(modifiedAt));
    }
    if (isTauriRuntime()) {
      return `${getPdimgBaseUrl()}/photo?${q.toString()}`;
    }
    return `/api/photo/image?${q.toString()}`;
  },

  getBinaryRecycleBinUrl(recycleId: string): string {
    const encoded = encodeURIComponent(recycleId);
    if (isTauriRuntime()) {
      return `${getPdimgBaseUrl()}/bin?id=${encoded}`;
    }
    return `/api/recycle-bin/image?id=${encoded}`;
  },

  isImageUrlLoaded(url: string): boolean {
    return isImageUrlLoaded(url);
  },

  markImageUrlLoaded(url: string): void {
    markImageUrlLoaded(url);
  },

  getPhotoMeta(folder: string, fileName: string): Promise<CachedImageRecord | null> {
    if (isTauriRuntime()) {
      return tauriInvoke<CachedImageRecord>('get_photo_meta', { folder, fileName });
    }
    return Promise.resolve(null);
  },

  getCachedImageEntry(
    folder: string,
    fileName: string,
    variant: 'small' | 'view' | 'original',
    cacheKey?: number
  ): ImageWithMeta | null {
    if (!isTauriRuntime()) return null;
    const key = `${folder}|${fileName}|${variant}|${cacheKey ?? 0}`;
    return dataUrlCache.get(key) ?? null;
  },

  async resolveImageWithMeta(
    folder: string,
    fileName: string,
    variant: 'small' | 'view' | 'original',
    cacheKey?: number,
    priority?: ImageLoadPriority
  ): Promise<ImageWithMeta> {
    if (!isTauriRuntime()) {
      return { src: api.getImageUrl(folder, fileName, variant, cacheKey) };
    }
    const key = `${folder}|${fileName}|${variant}|${cacheKey ?? 0}`;
    const hit = dataUrlCache.get(key);
    if (hit) return hit;

    const existing = inFlightLoads.get(key);
    if (existing) return existing;

    const lane: ImageLoadPriority = priority ?? (variant === 'small' ? 'grid' : 'active');
    const promise = enqueueImageLoad(lane, async () => {
      const payload = await tauriInvoke<{ dataUrl: string; meta: CachedImageRecord | null }>(
        'get_photo_thumb_and_meta',
        {
          folder,
          fileName,
          variant,
        }
      );
      return cacheImageEntry(key, {
        src: payload.dataUrl,
        meta: payload.meta ?? undefined,
      });
    }).finally(() => {
      inFlightLoads.delete(key);
    });

    inFlightLoads.set(key, promise);
    return promise;
  },

  async resolveImageSrc(
    folder: string,
    fileName: string,
    variant: 'small' | 'view' | 'original',
    cacheKey?: number
  ): Promise<string> {
    const res = await api.resolveImageWithMeta(folder, fileName, variant, cacheKey);
    return res.src;
  },

  async resolveRecycleBinSrc(recycleId: string): Promise<string> {
    if (!isTauriRuntime()) {
      return api.getRecycleBinImageUrl(recycleId);
    }
    const key = `bin|${recycleId}`;
    const hit = dataUrlCache.get(key);
    if (hit) return hit.src;
    const entry = await enqueueImageLoad('grid', async () => {
      const url = await tauriInvoke<string>('get_recycle_bin_data_url', { recycleId });
      return cacheImageEntry(key, { src: url });
    });
    return entry.src;
  },

  ratePhoto(
    folder: string,
    fileName: string,
    rating: number
  ): Promise<{ exif: ExifMetadata; previousRating: number; undoAction: UndoAction; staged?: boolean }> {
    if (isTauriRuntime()) return tauriInvoke('rate_photo', { folder, fileName, rating });
    return requestJson('/api/photo/rate', {
      method: 'POST',
      body: JSON.stringify({ folder, fileName, rating }),
    });
  },

  bulkRatePhotos(folder: string, ratingFilter: RatingFilter, rating: number): Promise<BulkRateResult> {
    if (isTauriRuntime()) {
      return tauriInvoke('bulk_rate_photos', { folder, ratingFilter, rating });
    }
    return requestJson('/api/folder/bulk-rate', {
      method: 'POST',
      body: JSON.stringify({ folder, ratingFilter, rating }),
    });
  },

  renamePhoto(folder: string, fileName: string, newFileName: string): Promise<RenamePhotoResult> {
    if (isTauriRuntime()) {
      return tauriInvoke('rename_photo', { folder, fileName, newFileName });
    }
    return requestJson('/api/photo/rename', {
      method: 'POST',
      body: JSON.stringify({ folder, fileName, newFileName }),
    });
  },

  applyChanges(folder: string): Promise<ApplyChangesResult> {
    if (isTauriRuntime()) {
      return tauriInvoke('apply_pending_changes', { folder });
    }
    return requestJson('/api/folder/apply-changes', {
      method: 'POST',
      body: JSON.stringify({ folder }),
    });
  },

  getApplyProgress(): Promise<ApplyProgress> {
    if (isTauriRuntime()) {
      return tauriInvoke('get_apply_progress');
    }
    return requestJson('/api/folder/apply-progress');
  },

  runBulkRename(scope: 'folder' | 'library', folder?: string): Promise<RenameResult> {
    if (isTauriRuntime()) {
      return tauriInvoke('run_python_bulk_rename', { scope, folder: folder ?? null });
    }
    return requestJson('/api/rename', {
      method: 'POST',
      body: JSON.stringify({ scope, folder: folder ?? '' }),
    });
  },

  deletePhoto(
    folder: string,
    fileName: string
  ): Promise<{ entry: RecycleBinEntry; undoAction: UndoAction; staged?: boolean }> {
    if (isTauriRuntime()) return tauriInvoke('delete_photo', { folder, fileName });
    return requestJson('/api/photo/delete', {
      method: 'POST',
      body: JSON.stringify({ folder, fileName }),
    });
  },

  undo(): Promise<{
    empty: boolean;
    action?: UndoAction;
    folder?: string;
    fileName?: string;
    restoredRating?: number;
    remainingUndo?: number;
  }> {
    if (isTauriRuntime()) return tauriInvoke('undo_last_action');
    return requestJson('/api/undo', { method: 'POST' });
  },

  getUndoHistory(): Promise<{ count: number; top: UndoAction | null }> {
    if (isTauriRuntime()) return tauriInvoke('get_undo_history');
    return requestJson('/api/undo/history');
  },

  async getRecycleBin(): Promise<{ items: RecycleBinEntry[] }> {
    if (isTauriRuntime()) {
      const items = await tauriInvoke<RecycleBinEntry[]>('list_recycle_bin');
      return { items };
    }
    return requestJson('/api/recycle-bin');
  },

  getRecycleBinImageUrl(recycleId: string): string {
    return `/api/recycle-bin/image?id=${encodeURIComponent(recycleId)}`;
  },

  restoreRecycleBinItem(recycleId: string): Promise<{ folder: string; fileName: string }> {
    if (isTauriRuntime()) return tauriInvoke('restore_from_recycle_bin', { recycleId });
    return requestJson('/api/recycle-bin/restore', {
      method: 'POST',
      body: JSON.stringify({ recycleId }),
    });
  },

  async deleteRecycleBinItemPermanently(recycleId: string): Promise<{ ok: boolean }> {
    if (isTauriRuntime()) {
      await tauriInvoke('delete_recycle_bin_permanently', { recycleId });
      return { ok: true };
    }
    return requestJson('/api/recycle-bin/delete', {
      method: 'POST',
      body: JSON.stringify({ recycleId }),
    });
  },

  async emptyRecycleBin(): Promise<{ ok: boolean; deletedCount: number }> {
    if (isTauriRuntime()) {
      const deletedCount = await tauriInvoke<number>('empty_recycle_bin');
      return { ok: true, deletedCount };
    }
    return requestJson('/api/recycle-bin/empty', { method: 'POST' });
  },

  async getCacheStats(folder?: string): Promise<{ stats: DirectoryCacheStats[] }> {
    if (isTauriRuntime()) {
      const stats = await tauriInvoke<DirectoryCacheStats[]>('get_cache_stats', {
        folder: folder ?? null,
      });
      return { stats };
    }
    const q = folder !== undefined ? `?folder=${encodeURIComponent(folder)}` : '';
    return requestJson(`/api/cache/stats${q}`);
  },

  async rebuildCache(folder?: string): Promise<{ foldersRebuilt: number; photosRebuilt: number }> {
    clearImageDataCache();
    if (isTauriRuntime()) {
      return tauriInvoke('rebuild_cache', { folder: folder ?? null });
    }
    return requestJson('/api/cache/rebuild', {
      method: 'POST',
      body: JSON.stringify(folder !== undefined ? { folder } : {}),
    });
  },

  async getRepoInfo(): Promise<{ files: RepoFileInfo[] }> {
    if (isTauriRuntime()) {
      const files = await tauriInvoke<RepoFileInfo[]>('get_repo_info');
      return { files };
    }
    return requestJson('/api/repo/info');
  },

  startBackgroundScan(): Promise<BackgroundScanStatus> {
    if (isTauriRuntime()) {
      return tauriInvoke<BackgroundScanStatus>('start_background_scan');
    }
    return Promise.resolve({
      state: 'idle',
      cachedFiles: 0,
      totalFiles: 0,
      scannedFolders: 0,
      totalFolders: 0,
      currentFolder: '',
      currentFile: '',
      percent: 0,
    });
  },

  pauseBackgroundScan(): Promise<BackgroundScanStatus> {
    if (isTauriRuntime()) {
      return tauriInvoke<BackgroundScanStatus>('pause_background_scan');
    }
    return Promise.resolve({
      state: 'paused',
      cachedFiles: 0,
      totalFiles: 0,
      scannedFolders: 0,
      totalFolders: 0,
      currentFolder: '',
      currentFile: '',
      percent: 0,
    });
  },

  setBackgroundScanFocus(folder: string, fileName?: string | null): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke<void>('set_background_scan_focus', {
        folder,
        fileName: fileName ?? null,
      });
    }
    return Promise.resolve();
  },

  getBackgroundScanStatus(): Promise<BackgroundScanStatus> {
    if (isTauriRuntime()) {
      return tauriInvoke<BackgroundScanStatus>('get_background_scan_status');
    }
    return Promise.resolve({
      state: 'idle',
      cachedFiles: 0,
      totalFiles: 0,
      scannedFolders: 0,
      totalFolders: 0,
      currentFolder: '',
      currentFile: '',
      percent: 0,
    });
  },

  getPerfLogInfo(): Promise<PerfLogInfo> {
    if (isTauriRuntime()) {
      return tauriInvoke<PerfLogInfo>('get_perf_log_info');
    }
    return Promise.resolve({
      enabled: false,
      path: '',
      sizeBytes: 0,
    });
  },

  clearPerfLog(): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke<void>('clear_perf_log');
    }
    return Promise.resolve();
  },

  logPerfEvent(event: string, details: string): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke<void>('log_perf_event', { event, details }).catch(() => {});
    }
    return Promise.resolve();
  },
};

export function formatFileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function formatDateShort(raw: string | number): string {
  if (!raw) return '';
  if (typeof raw === 'string' && /^\d{4}:\d{2}:\d{2}/.test(raw)) {
    const normalized = raw.slice(0, 10).replace(/:/g, '-') + 'T' + (raw.slice(11, 19) || '00:00:00');
    const parsed = new Date(normalized);
    if (!Number.isNaN(parsed.getTime())) {
      return parsed.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
    }
  }
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return String(raw);
  return d.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
}
