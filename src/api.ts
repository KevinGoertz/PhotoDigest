import {
  AppConfig,
  CachedImageRecord,
  DirectoryCacheStats,
  DirectoryNode,
  DirectorySortOrder,
  ExifMetadata,
  RatingFilter,
  RecycleBinEntry,
  RepoFileInfo,
  UndoAction,
} from './types';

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
    return requestJson('/api/config');
  },

  saveConfig(config: AppConfig): Promise<AppConfig> {
    return requestJson('/api/config', {
      method: 'PUT',
      body: JSON.stringify(config),
    });
  },

  getTree(sort?: DirectorySortOrder): Promise<{
    root: DirectoryNode;
    recycleBinCount: number;
    libraryPath: string;
  }> {
    const q = sort ? `?sort=${encodeURIComponent(sort)}` : '';
    return requestJson(`/api/tree${q}`);
  },

  getFolderPhotos(
    folder: string,
    rating: RatingFilter
  ): Promise<{
    folder: string;
    photos: CachedImageRecord[];
    totalInFolder: number;
    dbSizeBytes: number;
    rebuiltCount: number;
    cacheMaxEdge: number;
  }> {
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

  ratePhoto(
    folder: string,
    fileName: string,
    rating: number
  ): Promise<{ exif: ExifMetadata; previousRating: number; undoAction: UndoAction }> {
    return requestJson('/api/photo/rate', {
      method: 'POST',
      body: JSON.stringify({ folder, fileName, rating }),
    });
  },

  deletePhoto(
    folder: string,
    fileName: string
  ): Promise<{ entry: RecycleBinEntry; undoAction: UndoAction }> {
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
    return requestJson('/api/undo', { method: 'POST' });
  },

  getUndoHistory(): Promise<{ count: number; top: UndoAction | null }> {
    return requestJson('/api/undo/history');
  },

  getRecycleBin(): Promise<{ items: RecycleBinEntry[] }> {
    return requestJson('/api/recycle-bin');
  },

  getRecycleBinImageUrl(recycleId: string): string {
    return `/api/recycle-bin/image?id=${encodeURIComponent(recycleId)}`;
  },

  restoreRecycleBinItem(recycleId: string): Promise<{ folder: string; fileName: string }> {
    return requestJson('/api/recycle-bin/restore', {
      method: 'POST',
      body: JSON.stringify({ recycleId }),
    });
  },

  deleteRecycleBinItemPermanently(recycleId: string): Promise<{ ok: boolean }> {
    return requestJson('/api/recycle-bin/delete', {
      method: 'POST',
      body: JSON.stringify({ recycleId }),
    });
  },

  emptyRecycleBin(): Promise<{ ok: boolean; deletedCount: number }> {
    return requestJson('/api/recycle-bin/empty', { method: 'POST' });
  },

  getCacheStats(folder?: string): Promise<{ stats: DirectoryCacheStats[] }> {
    const q = folder !== undefined ? `?folder=${encodeURIComponent(folder)}` : '';
    return requestJson(`/api/cache/stats${q}`);
  },

  rebuildCache(folder?: string): Promise<{ foldersRebuilt: number; photosRebuilt: number }> {
    return requestJson('/api/cache/rebuild', {
      method: 'POST',
      body: JSON.stringify(folder !== undefined ? { folder } : {}),
    });
  },

  getRepoInfo(): Promise<{ files: RepoFileInfo[] }> {
    return requestJson('/api/repo/info');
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
