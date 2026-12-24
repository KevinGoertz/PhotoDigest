import {
  FilePenLine,
  Grid,
  Maximize2,
  Monitor,
  Moon,
  PanelLeftClose,
  PanelLeftOpen,
  Settings,
  Star,
  Sun,
  Undo2,
} from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, clearImageDataCache, formatFileSize } from './api';
import { BulkRateModal } from './components/BulkRateModal';
import { DirectoryTree } from './components/DirectoryTree';
import { ImageViewer } from './components/ImageViewer';
import { RecycleBinView } from './components/RecycleBinView';
import { RenameModal } from './components/RenameModal';
import { SettingsModal } from './components/SettingsModal';
import { SnapshotGrid } from './components/SnapshotGrid';
import { useTheme } from './hooks/useTheme';
import { RATING_GUIDES, getRatingFilterTooltip, serializeRatingFilter } from './ratings';
import {
  AppConfig,
  BackgroundScanStatus,
  CachedImageRecord,
  DirectoryNode,
  DirectorySortOrder,
  RatingFilter,
  RecycleBinEntry,
  ViewMode,
} from './types';

function attachChildren(node: DirectoryNode, targetPath: string, children: DirectoryNode[]): DirectoryNode {
  if (node.path === targetPath) {
    return { ...node, children, hasChildren: children.length > 0 };
  }
  if (node.children.length === 0) return node;
  return {
    ...node,
    children: node.children.map((c) => attachChildren(c, targetPath, children)),
  };
}

function findFirstFolderWithPhotos(node: DirectoryNode): string | null {
  if (node.photoCount > 0) return node.path;
  for (const child of node.children) {
    if (child.photoCount > 0) return child.path;
  }
  for (const child of node.children) {
    const found = findFirstFolderWithPhotos(child);
    if (found !== null) return found;
  }
  return null;
}

export default function App() {
  const { preference: themePreference, setPreference: setThemePreference } = useTheme();

  const [config, setConfig] = useState<AppConfig>({
    libraryPath: '',
    viewMaxEdge: 1600,
    thumbQuality: 88,
    dirSortOrder: 'name-asc',
    pythonRenameScriptPath: '',
    perfLogEnabled: false,
  });
  const [treeRoot, setTreeRoot] = useState<DirectoryNode | null>(null);
  const [recycleBinCount, setRecycleBinCount] = useState(0);
  const [expandedPaths, setExpandedPaths] = useState<Set<string>>(new Set(['']));
  const [loadingPaths, setLoadingPaths] = useState<Set<string>>(new Set());
  const [sidebarOpen, setSidebarOpen] = useState(true);

  const [selectedFolder, setSelectedFolder] = useState<string>('');
  const [isRecycleBinSelected, setIsRecycleBinSelected] = useState(false);
  const [viewMode, setViewMode] = useState<ViewMode>('grid');
  const [selectedRatings, setSelectedRatings] = useState<number[]>([]);
  const ratingFilter: RatingFilter = serializeRatingFilter(selectedRatings);

  const [photos, setPhotos] = useState<CachedImageRecord[]>([]);
  const [totalInFolder, setTotalInFolder] = useState(0);
  const [dbSizeBytes, setDbSizeBytes] = useState(0);
  const [cacheVersion, setCacheVersion] = useState(1);
  const [loadingPhotos, setLoadingPhotos] = useState(true);
  const [folderError, setFolderError] = useState<string | null>(null);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [showExif, setShowExif] = useState(true);

  const [recycleItems, setRecycleItems] = useState<RecycleBinEntry[]>([]);
  const [loadingRecycle, setLoadingRecycle] = useState(false);
  const [undoCount, setUndoCount] = useState(0);

  const [settingsOpen, setSettingsOpen] = useState(false);
  const [bulkRateOpen, setBulkRateOpen] = useState(false);
  const [bulkRateBusy, setBulkRateBusy] = useState(false);
  const [renameOpen, setRenameOpen] = useState(false);
  const [scanStatus, setScanStatus] = useState<BackgroundScanStatus | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const initializedRef = useRef(false);
  const folderReqIdRef = useRef(0);

  const showToast = useCallback((message: string) => {
    setToast(message);
    if (toastTimerRef.current) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
    }, 2100);
  }, []);

  const refreshTree = useCallback(async (sort?: DirectorySortOrder) => {
    const res = await api.getTree(sort);
    setTreeRoot(res.root);
    setRecycleBinCount(res.recycleBinCount);
    return res.root;
  }, []);

  const refreshUndoCount = useCallback(async () => {
    try {
      const h = await api.getUndoHistory();
      setUndoCount(h.count);
    } catch {
      // ignore
    }
  }, []);

  const loadFolder = useCallback(
    async (folder: string, filter: RatingFilter, focusFileName?: string) => {
      const reqId = ++folderReqIdRef.current;
      setLoadingPhotos(true);
      setFolderError(null);
      try {
        const res = await api.getFolderPhotos(folder, filter);
        if (reqId !== folderReqIdRef.current) return;
        setPhotos(res.photos);
        setTotalInFolder(res.totalInFolder);
        setDbSizeBytes(res.dbSizeBytes);
        if (focusFileName) {
          const idx = res.photos.findIndex((p) => p.fileName === focusFileName);
          setSelectedIndex(idx >= 0 ? idx : 0);
        } else {
          setSelectedIndex((prev) => (res.photos.length === 0 ? 0 : Math.min(prev, res.photos.length - 1)));
        }
      } catch (err) {
        if (reqId !== folderReqIdRef.current) return;
        const msg = err instanceof Error ? err.message : 'Unable to load folder';
        setPhotos([]);
        setTotalInFolder(0);
        setDbSizeBytes(0);
        setFolderError(msg);
        showToast(msg);
      } finally {
        if (reqId === folderReqIdRef.current) {
          setLoadingPhotos(false);
        }
      }
    },
    [showToast]
  );

  const handlePhotoMetaLoaded = useCallback((fileName: string, meta: CachedImageRecord) => {
    setPhotos((prev) => {
      const idx = prev.findIndex((p) => p.fileName === fileName);
      if (idx === -1) return prev;
      const cur = prev[idx];
      const nextWidth = meta.width > 0 ? meta.width : cur.width;
      const nextHeight = meta.height > 0 ? meta.height : cur.height;
      const nextUpdatedAt = meta.updatedAt > 0 ? meta.updatedAt : cur.updatedAt;
      if (
        cur.rating === meta.rating &&
        cur.width === nextWidth &&
        cur.height === nextHeight &&
        cur.updatedAt === nextUpdatedAt &&
        cur.dateTaken === meta.dateTaken
      ) {
        return prev;
      }
      const next = prev.slice();
      next[idx] = {
        ...cur,
        rating: meta.rating,
        width: nextWidth,
        height: nextHeight,
        dateTaken: meta.dateTaken || cur.dateTaken,
        exif: meta.exif,
        cacheMaxEdge: meta.cacheMaxEdge || cur.cacheMaxEdge,
        updatedAt: nextUpdatedAt,
      };
      return next;
    });
  }, []);

  const loadRecycleBin = useCallback(async () => {
    setLoadingRecycle(true);
    try {
      const res = await api.getRecycleBin();
      setRecycleItems(res.items);
      setRecycleBinCount(res.items.length);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to load Recycle Bin');
    } finally {
      setLoadingRecycle(false);
    }
  }, [showToast]);

  // Initial load
  useEffect(() => {
    if (initializedRef.current) return;
    initializedRef.current = true;

    (async () => {
      try {
        const cfg = await api.getConfig();
        setConfig(cfg);
        const root = await refreshTree(cfg.dirSortOrder);
        // Only expand the root node by default so large libraries stay instant
        setExpandedPaths(new Set(['']));
        const firstFolder = findFirstFolderWithPhotos(root) ?? '';
        setSelectedFolder(firstFolder);
        await Promise.all([loadFolder(firstFolder, 'all'), refreshUndoCount()]);
        await api.setBackgroundScanFocus(firstFolder, null);
        const status = await api.startBackgroundScan();
        setScanStatus(status);
      } catch (err) {
        const msg = err instanceof Error ? err.message : 'Failed to initialize library';
        setFolderError(msg);
        showToast(msg);
        setLoadingPhotos(false);
      }
    })();
  }, [refreshTree, loadFolder, refreshUndoCount, showToast]);

  const focusedFileName = !isRecycleBinSelected ? photos[selectedIndex]?.fileName ?? null : null;

  // Keep the background cache scanner prioritized around whatever folder/photo the user is viewing.
  useEffect(() => {
    if (!initializedRef.current || isRecycleBinSelected) return;
    api.setBackgroundScanFocus(selectedFolder, focusedFileName).catch(() => {});
  }, [selectedFolder, focusedFileName, isRecycleBinSelected]);

  // Poll scan progress only while Settings is open or a scan is actively running (stops at 100%).
  useEffect(() => {
    if (!settingsOpen && scanStatus?.state !== 'scanning') return;
    let active = true;
    const fetchStatus = () => {
      api
        .getBackgroundScanStatus()
        .then((next) => {
          if (active) setScanStatus(next);
        })
        .catch(() => {});
    };
    fetchStatus();
    const timer = window.setInterval(fetchStatus, 1800);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [settingsOpen, scanStatus?.state]);

  // Silently refresh the active folder's cached metadata/DB size while background scanning runs
  // (and once when it completes) so the header `(X/Y cached)` count climbs live without flicker.
  const prevScanStateRef = useRef<BackgroundScanStatus['state'] | undefined>(undefined);
  useEffect(() => {
    const curState = scanStatus?.state;
    const prevState = prevScanStateRef.current;
    prevScanStateRef.current = curState;

    if (isRecycleBinSelected || !initializedRef.current) return;
    const justFinished = prevState === 'scanning' && curState === 'complete';
    if (curState !== 'scanning' && !justFinished) return;

    let active = true;
    const silentRefresh = () => {
      const targetFolder = selectedFolder;
      const targetFilter = ratingFilter;
      const reqId = folderReqIdRef.current;
      api
        .getFolderPhotos(targetFolder, targetFilter)
        .then((res) => {
          if (!active || reqId !== folderReqIdRef.current) return;
          setDbSizeBytes((prev) => (prev === res.dbSizeBytes ? prev : res.dbSizeBytes));
          setTotalInFolder((prev) => (prev === res.totalInFolder ? prev : res.totalInFolder));
          setPhotos((prev) => {
            if (prev.length !== res.photos.length) return res.photos;
            let changed = false;
            for (let i = 0; i < prev.length; i++) {
              if (
                prev[i].fileName !== res.photos[i].fileName ||
                prev[i].updatedAt !== res.photos[i].updatedAt ||
                prev[i].cacheMaxEdge !== res.photos[i].cacheMaxEdge
              ) {
                changed = true;
                break;
              }
            }
            return changed ? res.photos : prev;
          });
        })
        .catch(() => {});
    };

    if (justFinished) {
      silentRefresh();
      return () => {
        active = false;
      };
    }

    const timer = window.setInterval(silentRefresh, 8000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [scanStatus?.state, isRecycleBinSelected, selectedFolder, ratingFilter]);

  const handleStartScan = useCallback(async () => {
    try {
      await api.setBackgroundScanFocus(selectedFolder, focusedFileName);
      const status = await api.startBackgroundScan();
      setScanStatus(status);
    } catch {
      // ignore
    }
  }, [selectedFolder, focusedFileName]);

  const handlePauseScan = useCallback(async () => {
    try {
      const status = await api.pauseBackgroundScan();
      setScanStatus(status);
    } catch {
      // ignore
    }
  }, []);

  const handleSelectFolder = useCallback(
    (folderPath: string) => {
      clearImageDataCache();
      setIsRecycleBinSelected(false);
      setSelectedFolder(folderPath);
      setSelectedIndex(0);
      loadFolder(folderPath, ratingFilter);
    },
    [loadFolder, ratingFilter]
  );

  const handleSelectRecycleBin = useCallback(() => {
    setIsRecycleBinSelected(true);
    loadRecycleBin();
  }, [loadRecycleBin]);

  const handleToggleExpand = useCallback(
    async (node: DirectoryNode) => {
      const folderPath = node.path;
      const isExpanded = expandedPaths.has(folderPath);
      if (isExpanded) {
        setExpandedPaths((prev) => {
          const next = new Set(prev);
          next.delete(folderPath);
          return next;
        });
        return;
      }

      setExpandedPaths((prev) => {
        const next = new Set(prev);
        next.add(folderPath);
        return next;
      });

      const needsFetch = node.children.length === 0 && (node.hasChildren ?? false);
      if (needsFetch) {
        setLoadingPaths((prev) => new Set(prev).add(folderPath));
        try {
          const children = await api.getFolderChildren(folderPath, config.dirSortOrder);
          setTreeRoot((prevRoot) => (prevRoot ? attachChildren(prevRoot, folderPath, children) : prevRoot));
        } catch (err) {
          showToast(err instanceof Error ? err.message : 'Unable to expand folder');
        } finally {
          setLoadingPaths((prev) => {
            const next = new Set(prev);
            next.delete(folderPath);
            return next;
          });
        }
      }
    },
    [expandedPaths, config.dirSortOrder, showToast]
  );

  const handleSortOrderChange = useCallback(
    async (sort: DirectorySortOrder) => {
      const nextCfg = { ...config, dirSortOrder: sort };
      setConfig(nextCfg);
      try {
        await api.saveConfig(nextCfg);
        await refreshTree(sort);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Could not save sort order');
      }
    },
    [config, refreshTree, showToast]
  );

  const handleToggleRatingFilter = useCallback(
    (value: number | 'all') => {
      let nextSelected: number[];
      if (value === 'all') {
        nextSelected = [];
      } else if (selectedRatings.includes(value)) {
        nextSelected = selectedRatings.filter((r) => r !== value);
      } else {
        const candidate = [...selectedRatings, value].sort((a, b) => a - b);
        nextSelected = candidate.length >= 6 ? [] : candidate;
      }
      const nextSerialized = serializeRatingFilter(nextSelected);
      setSelectedRatings(nextSelected);
      setSelectedIndex(0);
      if (!isRecycleBinSelected) {
        loadFolder(selectedFolder, nextSerialized);
      }
    },
    [selectedRatings, isRecycleBinSelected, selectedFolder, loadFolder]
  );

  const handleBulkRateConfirm = useCallback(
    async (targetRating: number) => {
      setBulkRateBusy(true);
      try {
        const res = await api.bulkRatePhotos(selectedFolder, ratingFilter, targetRating);
        setBulkRateOpen(false);
        const label = RATING_GUIDES[res.rating]?.shortLabel ?? `${res.rating}★`;
        showToast(
          res.failedCount > 0
            ? `Set ${label} on ${res.updatedCount} photos (${res.failedCount} failed)`
            : `Set ${label} on ${res.updatedCount} photo${res.updatedCount === 1 ? '' : 's'}`
        );
        await loadFolder(selectedFolder, ratingFilter);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Bulk rating failed');
      } finally {
        setBulkRateBusy(false);
      }
    },
    [selectedFolder, ratingFilter, loadFolder, showToast]
  );

  const handleRatePhoto = useCallback(
    async (index: number, rating: number, advanceInViewer: boolean) => {
      const target = photos[index];
      if (!target) return;

      // Optimistic local state update so rapid keyboard triage stays instantaneous
      setPhotos((prev) =>
        prev.map((p, i) =>
          i === index
            ? {
                ...p,
                rating,
                exif: { ...p.exif, rating, exifRating: rating, xmpRating: rating },
              }
            : p
        )
      );

      if (advanceInViewer && viewMode === 'viewer' && index < photos.length - 1) {
        setSelectedIndex(index + 1);
      }

      try {
        const res = await api.ratePhoto(selectedFolder, target.fileName, rating);
        setPhotos((prev) =>
          prev.map((p) =>
            p.fileName === target.fileName ? { ...p, rating: res.exif.rating, exif: res.exif } : p
          )
        );
        setUndoCount((c) => c + 1);
        showToast(
          rating === 0
            ? `Cleared rating on ${target.fileName}`
            : `Rated ${target.fileName} · ${rating} star${rating === 1 ? '' : 's'} (EXIF & XMP)`
        );
        if (ratingFilter !== 'all') {
          await loadFolder(selectedFolder, ratingFilter);
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to write rating');
        await loadFolder(selectedFolder, ratingFilter, target.fileName);
      }
    },
    [photos, selectedFolder, viewMode, ratingFilter, loadFolder, showToast]
  );

  const handleDeleteCurrent = useCallback(async () => {
    const target = photos[selectedIndex];
    if (!target || isRecycleBinSelected) return;

    const removedIndex = selectedIndex;
    const nextPhotos = photos.filter((_, i) => i !== removedIndex);
    setPhotos(nextPhotos);
    setTotalInFolder((t) => Math.max(0, t - 1));
    setSelectedIndex(nextPhotos.length === 0 ? 0 : Math.min(removedIndex, nextPhotos.length - 1));

    try {
      await api.deletePhoto(selectedFolder, target.fileName);
      setUndoCount((c) => c + 1);
      setRecycleBinCount((c) => c + 1);
      showToast(`Moved ${target.fileName} to .recycle_bin — press Backspace to undo`);
      await refreshTree(config.dirSortOrder);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to delete photo');
      await loadFolder(selectedFolder, ratingFilter, target.fileName);
    }
  }, [photos, selectedIndex, isRecycleBinSelected, selectedFolder, config.dirSortOrder, ratingFilter, refreshTree, loadFolder, showToast]);

  const handleUndo = useCallback(async () => {
    try {
      const res = await api.undo();
      if (res.empty) {
        setUndoCount(0);
        showToast('Nothing to undo');
        return;
      }
      setUndoCount(res.remainingUndo ?? 0);
      const targetFolder = res.folder ?? selectedFolder;
      setIsRecycleBinSelected(false);
      setSelectedFolder(targetFolder);
      setSelectedRatings([]);
      await refreshTree(config.dirSortOrder);
      await loadFolder(targetFolder, 'all', res.fileName);

      if (res.action?.type === 'delete') {
        showToast(`Restored ${res.fileName} from .recycle_bin`);
      } else {
        showToast(
          `Reverted ${res.fileName} to ${res.restoredRating === 0 ? 'unrated' : `${res.restoredRating}★`}`
        );
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Undo failed');
    }
  }, [selectedFolder, config.dirSortOrder, refreshTree, loadFolder, showToast]);

  const handleSaveConfig = useCallback(
    async (next: AppConfig) => {
      const pathChanged = next.libraryPath !== config.libraryPath;
      const saved = await api.saveConfig(next);
      setConfig(saved);
      clearImageDataCache();
      setCacheVersion((v) => v + 1);
      setFolderError(null);
      showToast('Settings saved');

      // Refresh tree and folder asynchronously so the Settings modal closes immediately
      void (async () => {
        try {
          if (pathChanged) {
            setLoadingPhotos(true);
            setPhotos([]);
            setTotalInFolder(0);
            setDbSizeBytes(0);
            setIsRecycleBinSelected(false);
            setSelectedRatings([]);
            setSelectedIndex(0);
            setExpandedPaths(new Set(['']));
          }
          const root = await refreshTree(saved.dirSortOrder);
          if (pathChanged) {
            const target = findFirstFolderWithPhotos(root) ?? '';
            setSelectedFolder(target);
            await loadFolder(target, 'all');
            await api.setBackgroundScanFocus(target, null);
          } else if (!isRecycleBinSelected) {
            await loadFolder(selectedFolder, ratingFilter);
            await api.setBackgroundScanFocus(selectedFolder, photos[selectedIndex]?.fileName ?? null);
          }
          const status = await api.startBackgroundScan();
          setScanStatus(status);
        } catch (err) {
          const msg = err instanceof Error ? err.message : 'Unable to load library';
          setFolderError(msg);
          setLoadingPhotos(false);
          showToast(msg);
        }
      })();
    },
    [config.libraryPath, refreshTree, loadFolder, isRecycleBinSelected, selectedFolder, ratingFilter, showToast]
  );

  // Global keyboard shortcuts for ultra-fast photo triage
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (settingsOpen || bulkRateOpen || renameOpen) {
        if (e.key === 'Escape') {
          if (settingsOpen) setSettingsOpen(false);
          if (bulkRateOpen && !bulkRateBusy) setBulkRateOpen(false);
          if (renameOpen) setRenameOpen(false);
        }
        return;
      }
      const tag = (e.target as HTMLElement | null)?.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
      if (isRecycleBinSelected) return;

      if (e.key >= '1' && e.key <= '5' && !e.ctrlKey && !e.metaKey && !e.altKey) {
        if (photos[selectedIndex]) {
          e.preventDefault();
          handleRatePhoto(selectedIndex, Number(e.key), true);
        }
        return;
      }

      if (e.key === '0' && !e.ctrlKey && !e.metaKey && !e.altKey) {
        if (photos[selectedIndex]) {
          e.preventDefault();
          handleRatePhoto(selectedIndex, 0, false);
        }
        return;
      }

      if (e.key === 'Delete') {
        if (photos[selectedIndex]) {
          e.preventDefault();
          handleDeleteCurrent();
        }
        return;
      }

      if (e.key === 'Backspace') {
        e.preventDefault();
        handleUndo();
        return;
      }

      if (e.key === 'ArrowRight') {
        e.preventDefault();
        setSelectedIndex((prev) => Math.min(Math.max(0, photos.length - 1), prev + 1));
        return;
      }

      if (e.key === 'ArrowLeft') {
        e.preventDefault();
        setSelectedIndex((prev) => Math.max(0, prev - 1));
        return;
      }

      if (e.key === 'Enter' && viewMode === 'grid' && photos[selectedIndex]) {
        e.preventDefault();
        setViewMode('viewer');
        return;
      }

      if (e.key === 'Escape' && viewMode === 'viewer') {
        e.preventDefault();
        setViewMode('grid');
        return;
      }

      if ((e.key === 'v' || e.key === 'V') && !e.ctrlKey && !e.metaKey && photos.length > 0) {
        e.preventDefault();
        setViewMode('viewer');
        return;
      }

      if ((e.key === 'g' || e.key === 'G') && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        setViewMode('grid');
        return;
      }

      if ((e.key === 'i' || e.key === 'I') && viewMode === 'viewer' && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        setShowExif((prev) => !prev);
      }
    };

    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    settingsOpen,
    bulkRateOpen,
    bulkRateBusy,
    renameOpen,
    isRecycleBinSelected,
    photos,
    selectedIndex,
    viewMode,
    handleRatePhoto,
    handleDeleteCurrent,
    handleUndo,
  ]);

  const cycleTheme = () => {
    const order = ['system', 'light', 'dark'] as const;
    const next = order[(order.indexOf(themePreference) + 1) % order.length];
    setThemePreference(next);
    showToast(`Theme: ${next.charAt(0).toUpperCase() + next.slice(1)}`);
  };

  const ThemeIcon = themePreference === 'dark' ? Moon : themePreference === 'light' ? Sun : Monitor;
  const folderBreadcrumbs = isRecycleBinSelected
    ? 'Recycle Bin'
    : selectedFolder
    ? selectedFolder.split('/').join(' / ')
    : 'Library Root';

  return (
    <div className="h-screen w-screen flex flex-col overflow-hidden bg-[var(--bg-canvas)] text-[var(--text-primary)]">
      {/* Clean 3-zone Top Bar */}
      <header className="h-12 px-4 border-b border-[var(--border-hairline)] bg-[var(--bg-surface)] flex items-center justify-between gap-8 shrink-0">
        <div className="flex items-center gap-3 min-w-0 shrink-0">
          <span className="font-display font-bold text-[15px] tracking-tight text-[var(--text-primary)] whitespace-nowrap shrink-0">
            PhotoDigest
          </span>
        </div>

        <div className="hidden md:flex items-center gap-2 min-w-0 flex-1 justify-center text-xs text-[var(--text-muted)]">
          <span className="font-mono truncate max-w-md" title={folderBreadcrumbs}>
            {folderBreadcrumbs}
          </span>
          {!isRecycleBinSelected && (
            <>
              <span aria-hidden="true">·</span>
              <span className="font-mono tabular-nums whitespace-nowrap shrink-0">
                {photos.length} photo{photos.length === 1 ? '' : 's'}
              </span>
              {dbSizeBytes > 0 && (() => {
                const cachedFreshCount = photos.filter(
                  (p) => p.updatedAt > 0 && p.cacheMaxEdge === config.viewMaxEdge
                ).length;
                const isPartial = photos.length > 0 && cachedFreshCount < photos.length;
                return (
                  <>
                    <span aria-hidden="true">·</span>
                    <span
                      className="font-mono tabular-nums whitespace-nowrap shrink-0"
                      title="Per-directory SQLite cache size and cached photo count at current resolution"
                    >
                      cache {formatFileSize(dbSizeBytes)}
                      {isPartial ? ` (${cachedFreshCount}/${photos.length} cached)` : ''}
                    </span>
                  </>
                );
              })()}
            </>
          )}
        </div>

        <div className="flex items-center gap-2 shrink-0">
          <button
            type="button"
            onClick={() => setSettingsOpen(true)}
            className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap shrink-0"
          >
            <Settings className="w-3.5 h-3.5" />
            Settings
          </button>
        </div>
      </header>

      {/* Main Split Workspace */}
      <div className="flex-1 flex min-h-0 overflow-hidden">
        {sidebarOpen && (
          <DirectoryTree
            root={treeRoot}
            selectedFolder={selectedFolder}
            isRecycleBinSelected={isRecycleBinSelected}
            recycleBinCount={recycleBinCount}
            expandedPaths={expandedPaths}
            loadingPaths={loadingPaths}
            sortOrder={config.dirSortOrder}
            onToggleExpand={handleToggleExpand}
            onSelectFolder={handleSelectFolder}
            onSelectRecycleBin={handleSelectRecycleBin}
            onSortOrderChange={handleSortOrderChange}
          />
        )}

        <main className="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden">
          {/* Workspace Toolbar */}
          <div className="h-11 px-4 border-b border-[var(--border-hairline)] bg-[var(--bg-surface)] flex items-center justify-between gap-3 shrink-0 overflow-x-auto">
            <div className="flex items-center gap-2 shrink-0">
              <button
                type="button"
                onClick={() => setSidebarOpen((s) => !s)}
                title={sidebarOpen ? 'Hide folder tree' : 'Show folder tree'}
                className="p-1.5 rounded-md text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors shrink-0"
              >
                {sidebarOpen ? <PanelLeftClose className="w-4 h-4" /> : <PanelLeftOpen className="w-4 h-4" />}
              </button>

              {!isRecycleBinSelected && (
                <>
                  <div className="w-px h-4 bg-[var(--border-hairline)] mx-1" aria-hidden="true" />
                  <div className="inline-flex items-center p-0.5 rounded-md bg-[var(--bg-subtle)] border border-[var(--border-hairline)]">
                    <button
                      type="button"
                      onClick={() => setViewMode('grid')}
                      className={`inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium rounded transition-colors whitespace-nowrap ${
                        viewMode === 'grid'
                          ? 'bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-sm'
                          : 'text-[var(--text-muted)] hover:text-[var(--text-primary)]'
                      }`}
                    >
                      <Grid className="w-3.5 h-3.5" />
                      Grid
                    </button>
                    <button
                      type="button"
                      onClick={() => setViewMode('viewer')}
                      className={`inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium rounded transition-colors whitespace-nowrap ${
                        viewMode === 'viewer'
                          ? 'bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-sm'
                          : 'text-[var(--text-muted)] hover:text-[var(--text-primary)]'
                      }`}
                    >
                      <Maximize2 className="w-3.5 h-3.5" />
                      Viewer
                    </button>
                  </div>
                </>
              )}
            </div>

            {!isRecycleBinSelected && (
              <div className="flex items-center gap-1 shrink-0" role="group" aria-label="Filter by star rating (multi-select)">
                <button
                  type="button"
                  onClick={() => handleToggleRatingFilter('all')}
                  aria-pressed={selectedRatings.length === 0}
                  title="Show all photos regardless of rating"
                  className={`px-2 py-1 text-xs rounded transition-colors whitespace-nowrap shrink-0 tabular-nums ${
                    selectedRatings.length === 0
                      ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                      : 'text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  All
                </button>
                {(
                  [
                    { val: 0, label: 'Unrated' },
                    { val: 1, label: '1★' },
                    { val: 2, label: '2★' },
                    { val: 3, label: '3★' },
                    { val: 4, label: '4★' },
                    { val: 5, label: '5★' },
                  ] as const
                ).map((item) => {
                  const active = selectedRatings.includes(item.val);
                  return (
                    <button
                      key={item.val}
                      type="button"
                      onClick={() => handleToggleRatingFilter(item.val)}
                      aria-pressed={active}
                      title={getRatingFilterTooltip(item.val)}
                      className={`px-2 py-1 text-xs rounded transition-colors whitespace-nowrap shrink-0 tabular-nums ${
                        active
                          ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                          : 'text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)]'
                      }`}
                    >
                      {item.label}
                    </button>
                  );
                })}

                <div className="w-px h-4 bg-[var(--border-hairline)] mx-1.5" aria-hidden="true" />

                <button
                  type="button"
                  disabled={photos.length === 0}
                  onClick={() => setBulkRateOpen(true)}
                  title="Set the same star rating on all photos in this folder matching the current filter"
                  className="inline-flex items-center gap-1 px-2 py-1 text-xs rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-40 transition-colors whitespace-nowrap shrink-0"
                >
                  <Star className="w-3 h-3" />
                  Rate All…
                </button>

                <button
                  type="button"
                  onClick={() => setRenameOpen(true)}
                  title="Run your Python bulk-rename script on the current folder or entire library"
                  className="inline-flex items-center gap-1 px-2 py-1 text-xs rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap shrink-0"
                >
                  <FilePenLine className="w-3 h-3" />
                  Rename…
                </button>
              </div>
            )}

            <div className="flex items-center gap-2 shrink-0">
              {undoCount > 0 && (
                <button
                  type="button"
                  onClick={handleUndo}
                  title="Undo last rating or delete (Backspace)"
                  className="inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium rounded-md text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap shrink-0"
                >
                  <Undo2 className="w-3.5 h-3.5" />
                  Undo
                  <span className="font-mono text-[11px] tabular-nums text-[var(--text-muted)]">({undoCount})</span>
                </button>
              )}

              <button
                type="button"
                onClick={cycleTheme}
                title={`Theme: ${themePreference} (click to cycle System / Light / Dark)`}
                className="inline-flex items-center gap-1.5 px-2.5 py-1 text-xs text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] rounded-md transition-colors whitespace-nowrap shrink-0 capitalize"
              >
                <ThemeIcon className="w-3.5 h-3.5" />
                {themePreference}
              </button>
            </div>
          </div>

          {/* Primary Viewport */}
          {isRecycleBinSelected ? (
            <RecycleBinView
              items={recycleItems}
              loading={loadingRecycle}
              onRestore={async (recycleId) => {
                try {
                  const restored = await api.restoreRecycleBinItem(recycleId);
                  await Promise.all([loadRecycleBin(), refreshTree(config.dirSortOrder), refreshUndoCount()]);
                  showToast(`Restored ${restored.fileName} to ${restored.folder || 'Library Root'}`);
                } catch (err) {
                  showToast(err instanceof Error ? err.message : 'Restore failed');
                }
              }}
              onDeletePermanently={async (recycleId) => {
                try {
                  await api.deleteRecycleBinItemPermanently(recycleId);
                  await Promise.all([loadRecycleBin(), refreshTree(config.dirSortOrder)]);
                  showToast('Permanently removed file from Recycle Bin');
                } catch (err) {
                  showToast(err instanceof Error ? err.message : 'Delete failed');
                }
              }}
              onEmptyBin={async () => {
                try {
                  const res = await api.emptyRecycleBin();
                  await Promise.all([loadRecycleBin(), refreshTree(config.dirSortOrder), refreshUndoCount()]);
                  showToast(`Emptied Recycle Bin (${res.deletedCount} removed)`);
                } catch (err) {
                  showToast(err instanceof Error ? err.message : 'Failed to empty Recycle Bin');
                }
              }}
            />
          ) : viewMode === 'viewer' ? (
            <ImageViewer
              folder={selectedFolder}
              photos={photos}
              currentIndex={selectedIndex}
              cacheVersion={cacheVersion}
              showExif={showExif}
              canUndo={undoCount > 0}
              viewMaxEdge={config.viewMaxEdge}
              onToggleExif={() => setShowExif((s) => !s)}
              onPrev={() => setSelectedIndex((prev) => Math.max(0, prev - 1))}
              onNext={() => setSelectedIndex((prev) => Math.min(Math.max(0, photos.length - 1), prev + 1))}
              onRate={(r) => handleRatePhoto(selectedIndex, r, true)}
              onDelete={handleDeleteCurrent}
              onUndo={handleUndo}
              onBackToGrid={() => setViewMode('grid')}
              onPhotoMetaLoaded={handlePhotoMetaLoaded}
            />
          ) : (
            <div className="flex-1 overflow-y-auto flex flex-col">
              <SnapshotGrid
                folder={selectedFolder}
                photos={photos}
                selectedIndex={selectedIndex}
                loading={loadingPhotos}
                error={folderError}
                ratingFilter={ratingFilter}
                totalInFolder={totalInFolder}
                cacheVersion={cacheVersion}
                onSelectIndex={setSelectedIndex}
                onOpenViewer={(idx) => {
                  setSelectedIndex(idx);
                  setViewMode('viewer');
                }}
                onRatePhoto={(idx, r) => handleRatePhoto(idx, r, false)}
                onPhotoMetaLoaded={handlePhotoMetaLoaded}
                onClearFilter={() => handleToggleRatingFilter('all')}
                onRetry={() => loadFolder(selectedFolder, ratingFilter)}
              />
            </div>
          )}
        </main>
      </div>

      {/* Subtle Action Toast */}
      {toast && (
        <div
          role="status"
          aria-live="polite"
          className="animate-toast fixed bottom-16 left-1/2 -translate-x-1/2 z-40 px-4 py-2 rounded-md bg-neutral-900 dark:bg-neutral-100 text-neutral-100 dark:text-neutral-900 text-xs font-medium shadow-lg whitespace-nowrap pointer-events-none"
        >
          {toast}
        </div>
      )}

      {/* Settings Modal */}
      <SettingsModal
        open={settingsOpen}
        config={config}
        currentFolder={selectedFolder}
        themePreference={themePreference}
        scanStatus={scanStatus}
        onStartScan={handleStartScan}
        onPauseScan={handlePauseScan}
        onClose={() => setSettingsOpen(false)}
        onSaveConfig={handleSaveConfig}
        onThemeChange={setThemePreference}
        onCacheRebuilt={() => {
          setCacheVersion((v) => v + 1);
          if (!isRecycleBinSelected) {
            loadFolder(selectedFolder, ratingFilter);
          }
          refreshTree(config.dirSortOrder);
          handleStartScan();
          showToast('Disk cache rebuilt');
        }}
      />

      {/* Bulk Rate Modal */}
      <BulkRateModal
        open={bulkRateOpen}
        folder={selectedFolder}
        selectedRatings={selectedRatings}
        matchedCount={photos.length}
        busy={bulkRateBusy}
        onClose={() => setBulkRateOpen(false)}
        onConfirm={handleBulkRateConfirm}
      />

      {/* Rename Photos Modal */}
      <RenameModal
        open={renameOpen}
        config={config}
        currentFolder={selectedFolder}
        onClose={() => setRenameOpen(false)}
        onSaveScriptPath={async (scriptPath) => {
          const saved = await api.saveConfig({ ...config, pythonRenameScriptPath: scriptPath });
          setConfig(saved);
        }}
        onRenameComplete={(res) => {
          clearImageDataCache();
          setCacheVersion((v) => v + 1);
          void refreshTree(config.dirSortOrder);
          if (!isRecycleBinSelected) {
            void loadFolder(selectedFolder, ratingFilter);
          }
          showToast(
            `Renamed ${res.scope === 'library' ? 'library' : 'folder'} · reconciled ${res.foldersReconciled} folder${res.foldersReconciled === 1 ? '' : 's'}`
          );
        }}
      />
    </div>
  );
}
