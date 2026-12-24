export type DirectorySortOrder = 'name-asc' | 'name-desc' | 'date-desc' | 'date-asc';
export type ThemePreference = 'system' | 'light' | 'dark';
export type ViewMode = 'grid' | 'viewer';
export type RatingFilter = string;

export interface AppConfig {
  libraryPath: string;
  viewMaxEdge: number;
  thumbQuality: number;
  dirSortOrder: DirectorySortOrder;
  pythonRenameScriptPath: string;
  perfLogEnabled?: boolean;
}

export interface ExifMetadata {
  rating: number;
  ratingPercent: number;
  xmpRating: number | null;
  exifRating: number | null;
  make?: string;
  model?: string;
  lensModel?: string;
  dateTimeOriginal?: string;
  exposureTime?: string;
  fNumber?: number;
  iso?: number;
  focalLength?: number;
  orientation?: number;
}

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

export interface DirectoryNode {
  name: string;
  path: string;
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
  type: 'rate' | 'delete';
  folder: string;
  fileName: string;
  previousRating: number;
  newRating?: number;
  recycleId?: string;
  timestamp: number;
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

export interface RepoFileInfo {
  path: string;
  description: string;
  exists: boolean;
  preview: string;
}

export interface BackgroundScanStatus {
  state: 'idle' | 'scanning' | 'paused' | 'complete' | 'error';
  cachedFiles: number;
  totalFiles: number;
  scannedFolders: number;
  totalFolders: number;
  currentFolder: string;
  currentFile: string;
  percent: number;
  lastError?: string;
}

export interface PerfLogInfo {
  enabled: boolean;
  path: string;
  sizeBytes: number;
}

export interface BulkRateResult {
  updatedCount: number;
  failedCount: number;
  rating: number;
}

export interface RenameResult {
  scope: 'folder' | 'library';
  targetPath: string;
  stdout: string;
  foldersReconciled: number;
  rowsPruned: number;
}
