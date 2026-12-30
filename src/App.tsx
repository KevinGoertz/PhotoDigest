import {
  Check,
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
  ApplyProgress,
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

function sortDirectoryNodes(nodes: DirectoryNode[], sortOrder?: DirectorySortOrder): DirectoryNode[] {
  const copy = nodes.slice();
  copy.sort((a, b) => {
    switch (sortOrder) {
      case 'name-desc':
        return b.name.toLowerCase().localeCompare(a.name.toLowerCase());
      case 'date-desc':
        return b.modifiedAt - a.modifiedAt;
      case 'date-asc':
        return a.modifiedAt - b.modifiedAt;
      default:
        return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
    }
  });
  return copy;
}

function indexTreeByPath(node: DirectoryNode, map: Map<string, DirectoryNode>) {
  map.set(node.path, node);
  for (const child of node.children) {
    indexTreeByPath(child, map);
  }
}

function mergeNodeWithPrev(
  fresh: DirectoryNode,
  prevMap: Map<string, DirectoryNode>,
  sortOrder?: DirectorySortOrder
): DirectoryNode {
  if (fresh.children.length > 0) {
    return {
      ...fresh,
      children: fresh.children.map((c) => mergeNodeWithPrev(c, prevMap, sortOrder)),
    };
  }
  if (fresh.hasChildren !== false) {
    const prevNode = prevMap.get(fresh.path);
    if (prevNode && prevNode.children.length > 0) {
      const mergedChildren = prevNode.children.map((c) => mergeNodeWithPrev(c, prevMap, sortOrder));
      return {
        ...fresh,
        hasChildren: true,
        children: sortDirectoryNodes(mergedChildren, sortOrder),
      };
    }
  }
  return fresh;
}

function mergeTreePreservingChildren(
  fresh: DirectoryNode,
  prev: DirectoryNode | null,
  sortOrder?: DirectorySortOrder
): DirectoryNode {
  if (!prev) return fresh;
  const prevMap = new Map<string, DirectoryNode>();
  indexTreeByPath(prev, prevMap);
  return mergeNodeWithPrev(fresh, prevMap, sortOrder);
}

function updateFolderCount(node: DirectoryNode, targetPath: string, delta: number): DirectoryNode {
  if (node.path === targetPath) {
    const nextCount = Math.max(0, node.photoCount + delta);
    const nextTotal = Math.max(0, node.totalPhotoCount + delta);
    if (nextCount === node.photoCount && nextTotal === node.totalPhotoCount) return node;
    return { ...node, photoCount: nextCount, totalPhotoCount: nextTotal };
  }
  if (node.children.length === 0) return node;
  let changed = false;
  const nextChildren = node.children.map((c) => {
    const updated = updateFolderCount(c, targetPath, delta);
    if (updated !== c) changed = true;
    return updated;
  });
  return changed ? { ...node, children: nextChildren } : node;
}

function deleteKey(folder: string, fileName: string): string {
  return `${folder}\0${fileName}`;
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
  const [ratingCounts, setRatingCounts] = useState<number[]>([0, 0, 0, 0, 0, 0]);
  const [dbSizeBytes, setDbSizeBytes] = useState(0);
  const [cachedCount, setCachedCount] = useState(0);
  const [isIndexing, setIsIndexing] = useState(false);
  const [viewsLoaded, setViewsLoaded] = useState(true);
  const [pendingCount, setPendingCount] = useState(0);
  const [pendingDeleteCount, setPendingDeleteCount] = useState(0);
  const [pendingRatingCount, setPendingRatingCount] = useState(0);
  const [pendingRenameCount, setPendingRenameCount] = useState(0);
  const [applyingChanges, setApplyingChanges] = useState(false);
  const [applyProgress, setApplyProgress] = useState<ApplyProgress | null>(null);
  const [applyCountdownSec, setApplyCountdownSec] = useState<number | null>(null);
  const [cacheVersion, setCacheVersion] = useState(1);
  const [loadingPhotos, setLoadingPhotos] = useState(true);
  const [folderError, setFolderError] = useState<string | null>(null);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [scrollTarget, setScrollTarget] = useState<{ fileName: string; tick: number } | null>(null);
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
  const photosRef = useRef<CachedImageRecord[]>([]);
  const selectedIndexRef = useRef(0);
  const deletedNamesRef = useRef<Set<string>>(new Set());

  useEffect(() => {
    photosRef.current = photos;
  }, [photos]);

  useEffect(() => {
    selectedIndexRef.current = selectedIndex;
  }, [selectedIndex]);

  const setSelectedIndexSync = useCallback((next: number | ((prev: number) => number)) => {
    const resolved = typeof next === 'function' ? next(selectedIndexRef.current) : next;
    selectedIndexRef.current = resolved;
    setSelectedIndex(resolved);
  }, []);

  const showToast = useCallback((message: string) => {
    setToast(message);
    if (toastTimerRef.current) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
    }, 2100);
  }, []);

  const refreshTree = useCallback(async (sort?: DirectorySortOrder, preserveExpanded = true) => {
    const res = await api.getTree(sort);
    setTreeRoot((prev) => (preserveExpanded ? mergeTreePreservingChildren(res.root, prev, sort) : res.root));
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
        const visiblePhotos = res.photos.filter(
          (p) => !deletedNamesRef.current.has(deleteKey(folder, p.fileName))
        );
        const hiddenCount = res.photos.length - visiblePhotos.length;
        const nextIndex = focusFileName
          ? Math.max(0, visiblePhotos.findIndex((p) => p.fileName === focusFileName))
          : visiblePhotos.length === 0
          ? 0
          : Math.min(selectedIndexRef.current, visiblePhotos.length - 1);
        photosRef.current = visiblePhotos;
        selectedIndexRef.current = nextIndex;
        setPhotos(visiblePhotos);
        setTotalInFolder(Math.max(0, res.totalInFolder - hiddenCount));
        if (res.ratingCounts && res.ratingCounts.length === 6) {
          setRatingCounts(res.ratingCounts);
        }
        setDbSizeBytes(res.dbSizeBytes);
        setCachedCount(res.cachedCount ?? visiblePhotos.filter((p) => p.hasThumb !== false).length);
        setIsIndexing(Boolean(res.indexing));
        setViewsLoaded(res.viewsLoaded ?? true);
        setPendingCount(res.pendingCount ?? 0);
        setPendingDeleteCount(res.pendingDeleteCount ?? 0);
        setPendingRatingCount(res.pendingRatingCount ?? 0);
        setPendingRenameCount(res.pendingRenameCount ?? 0);
        setSelectedIndex(nextIndex);
      } catch (err) {
        if (reqId !== folderReqIdRef.current) return;
        const msg = err instanceof Error ? err.message : 'Unable to load folder';
        photosRef.current = [];
        selectedIndexRef.current = 0;
        setPhotos([]);
        setTotalInFolder(0);
        setRatingCounts([0, 0, 0, 0, 0, 0]);
        setDbSizeBytes(0);
        setCachedCount(0);
        setIsIndexing(false);
        setViewsLoaded(true);
        setPendingCount(0);
        setPendingDeleteCount(0);
        setPendingRatingCount(0);
        setPendingRenameCount(0);
        setSelectedIndex(0);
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

  // Sync browser/tab title with app version
  useEffect(() => {
    document.title = `PhotoDigest v${__APP_VERSION__}`;
  }, []);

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

  // Non-overlapping live polling while the active folder's parallel workers generate thumbnails
  // (150ms cadence so each thumbnail appears as soon as it is ready) or stream views into RAM.
  useEffect(() => {
    if (isRecycleBinSelected || !initializedRef.current) return;
    if (!isIndexing && viewsLoaded) return;

    let active = true;
    let timerId: number | null = null;

    const scheduleNext = (delayMs: number) => {
      if (!active) return;
      timerId = window.setTimeout(pollActive, delayMs);
    };

    const pollActive = () => {
      const targetFolder = selectedFolder;
      const targetFilter = ratingFilter;
      const reqId = folderReqIdRef.current;
      api
        .getFolderPhotos(targetFolder, targetFilter)
        .then((res) => {
          if (!active || reqId !== folderReqIdRef.current) return;
          const visiblePhotos = res.photos.filter(
            (p) => !deletedNamesRef.current.has(deleteKey(targetFolder, p.fileName))
          );
          const hiddenCount = res.photos.length - visiblePhotos.length;
          setDbSizeBytes((prev) => (prev === res.dbSizeBytes ? prev : res.dbSizeBytes));
          setCachedCount(res.cachedCount ?? visiblePhotos.filter((p) => p.hasThumb !== false).length);
          const stillIndexing = Boolean(res.indexing);
          const viewsReady = res.viewsLoaded ?? true;
          setIsIndexing(stillIndexing);
          setViewsLoaded(viewsReady);
          setPendingCount(res.pendingCount ?? 0);
          setPendingDeleteCount(res.pendingDeleteCount ?? 0);
          setPendingRatingCount(res.pendingRatingCount ?? 0);
          setPendingRenameCount(res.pendingRenameCount ?? 0);
          if (res.ratingCounts && res.ratingCounts.length === 6) {
            const nextCounts = res.ratingCounts;
            setRatingCounts((prev) =>
              prev.every((v, i) => v === nextCounts[i]) ? prev : nextCounts
            );
          }
          setTotalInFolder((prev) => {
            const nextTotal = Math.max(0, res.totalInFolder - hiddenCount);
            return prev === nextTotal ? prev : nextTotal;
          });

          const prev = photosRef.current;
          let changed = prev.length !== visiblePhotos.length;
          if (!changed) {
            for (let i = 0; i < prev.length; i++) {
              if (
                prev[i].fileName !== visiblePhotos[i].fileName ||
                prev[i].hasThumb !== visiblePhotos[i].hasThumb ||
                prev[i].hasView !== visiblePhotos[i].hasView ||
                prev[i].rating !== visiblePhotos[i].rating ||
                prev[i].pendingFileName !== visiblePhotos[i].pendingFileName ||
                prev[i].updatedAt !== visiblePhotos[i].updatedAt
              ) {
                changed = true;
                break;
              }
            }
          }
          if (changed) {
            const curName = prev[selectedIndexRef.current]?.fileName;
            photosRef.current = visiblePhotos;
            setPhotos(visiblePhotos);
            if (curName) {
              const keptIdx = visiblePhotos.findIndex((p) => p.fileName === curName);
              const nextIdx =
                keptIdx >= 0
                  ? keptIdx
                  : visiblePhotos.length === 0
                  ? 0
                  : Math.min(selectedIndexRef.current, visiblePhotos.length - 1);
              if (nextIdx !== selectedIndexRef.current) {
                selectedIndexRef.current = nextIdx;
                setSelectedIndex(nextIdx);
              }
            }
          }
          if (stillIndexing || !viewsReady) {
            scheduleNext(stillIndexing ? 150 : 250);
          }
        })
        .catch(() => {
          scheduleNext(400);
        });
    };

    scheduleNext(isIndexing ? 120 : 200);
    return () => {
      active = false;
      if (timerId !== null) window.clearTimeout(timerId);
    };
  }, [isIndexing, viewsLoaded, isRecycleBinSelected, selectedFolder, ratingFilter]);

  // Poll Apply Changes progress + tick countdown smoothly toward 0s while writing to disk.
  useEffect(() => {
    if (!applyingChanges) {
      setApplyProgress(null);
      setApplyCountdownSec(null);
      return;
    }

    let active = true;
    const poll = () => {
      api
        .getApplyProgress()
        .then((p) => {
          if (!active) return;
          setApplyProgress(p);
          if (typeof p.etaSeconds === 'number' && Number.isFinite(p.etaSeconds)) {
            setApplyCountdownSec(Math.max(0, Math.ceil(p.etaSeconds)));
          }
        })
        .catch(() => {});
    };

    poll();
    const pollTimer = window.setInterval(poll, 200);
    const tickTimer = window.setInterval(() => {
      setApplyCountdownSec((prev) => (prev !== null && prev > 0 ? prev - 1 : prev));
    }, 1000);

    return () => {
      active = false;
      window.clearInterval(pollTimer);
      window.clearInterval(tickTimer);
    };
  }, [applyingChanges]);

  // Refresh tree cache badges once when background scanning completes.
  const prevScanStateRef = useRef<BackgroundScanStatus['state'] | undefined>(undefined);
  useEffect(() => {
    const curState = scanStatus?.state;
    const prevState = prevScanStateRef.current;
    prevScanStateRef.current = curState;
    if (prevState === 'scanning' && curState === 'complete') {
      void refreshTree(config.dirSortOrder);
    }
  }, [scanStatus?.state, config.dirSortOrder, refreshTree]);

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
      setViewMode('grid');
      setSelectedFolder(folderPath);
      setSelectedIndexSync(0);
      loadFolder(folderPath, ratingFilter);
    },
    [loadFolder, ratingFilter, setSelectedIndexSync]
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
      setSelectedIndexSync(0);
      if (!isRecycleBinSelected) {
        loadFolder(selectedFolder, nextSerialized);
      }
    },
    [selectedRatings, isRecycleBinSelected, selectedFolder, loadFolder, setSelectedIndexSync]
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
      const curPhotos = photosRef.current;
      const target = curPhotos[index];
      if (!target) return;

      // Optimistic local state update so rapid keyboard triage stays instantaneous
      const oldRating = Math.max(0, Math.min(5, Math.round(target.rating)));
      const newRating = Math.max(0, Math.min(5, Math.round(rating)));
      if (oldRating !== newRating) {
        setRatingCounts((prev) => {
          const next = prev.slice();
          next[oldRating] = Math.max(0, (next[oldRating] ?? 0) - 1);
          next[newRating] = (next[newRating] ?? 0) + 1;
          return next;
        });
      }
      const nextPhotos = curPhotos.map((p, i) =>
        i === index
          ? {
              ...p,
              rating,
              exif: { ...p.exif, rating, exifRating: rating, xmpRating: rating },
            }
          : p
      );
      photosRef.current = nextPhotos;
      setPhotos(nextPhotos);

      if (advanceInViewer && viewMode === 'viewer' && index < curPhotos.length - 1) {
        setSelectedIndexSync(index + 1);
      }

      try {
        const res = await api.ratePhoto(selectedFolder, target.fileName, rating);
        setPhotos((prev) => {
          const updated = prev.map((p) =>
            p.fileName === target.fileName
              ? {
                  ...p,
                  rating: res.exif.rating,
                  pendingRating: res.staged ? (rating === p.committedRating ? undefined : rating) : undefined,
                  exif: res.exif,
                }
              : p
          );
          photosRef.current = updated;
          return updated;
        });
        setUndoCount((c) => c + 1);
        if (res.staged) {
          await loadFolder(selectedFolder, ratingFilter);
          showToast(
            rating === 0
              ? `Staged clear rating on ${target.pendingFileName ?? target.fileName} — click Apply Changes to save`
              : `Staged ${rating}★ on ${target.pendingFileName ?? target.fileName} — click Apply Changes to save`
          );
        } else {
          showToast(
            rating === 0
              ? `Cleared rating on ${target.fileName}`
              : `Rated ${target.fileName} · ${rating} star${rating === 1 ? '' : 's'} (EXIF & XMP)`
          );
          if (ratingFilter !== 'all') {
            await loadFolder(selectedFolder, ratingFilter);
          }
        }
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Failed to write rating');
        await loadFolder(selectedFolder, ratingFilter, target.fileName);
      }
    },
    [selectedFolder, viewMode, ratingFilter, loadFolder, showToast, setSelectedIndexSync]
  );

  const handleRenamePhoto = useCallback(
    async (fileName: string, newFileName: string) => {
      const trimmed = newFileName.trim();
      if (!trimmed) return;
      try {
        const res = await api.renamePhoto(selectedFolder, fileName, trimmed);
        setPhotos((prev) => {
          const updated = prev.map((p) => (p.fileName === fileName ? { ...p, ...res.record } : p));
          photosRef.current = updated;
          return updated;
        });
        setUndoCount((c) => c + 1);
        await loadFolder(selectedFolder, ratingFilter, fileName);
        showToast(`Staged rename → ${res.record.pendingFileName ?? res.record.fileName}`);
      } catch (err) {
        showToast(err instanceof Error ? err.message : 'Rename failed');
        throw err;
      }
    },
    [selectedFolder, ratingFilter, loadFolder, showToast]
  );

  const handleApplyChanges = useCallback(async () => {
    if (applyingChanges || isRecycleBinSelected) return;
    setApplyingChanges(true);
    try {
      const res = await api.applyChanges(selectedFolder);
      deletedNamesRef.current.clear();
      clearImageDataCache();
      setCacheVersion((v) => v + 1);
      await Promise.all([
        loadFolder(selectedFolder, ratingFilter),
        refreshTree(config.dirSortOrder),
        refreshUndoCount(),
      ]);
      const parts: string[] = [];
      if (res.ratingsApplied > 0) parts.push(`${res.ratingsApplied} rating${res.ratingsApplied === 1 ? '' : 's'}`);
      if (res.renamesApplied > 0) parts.push(`${res.renamesApplied} rename${res.renamesApplied === 1 ? '' : 's'}`);
      if (res.deletesApplied > 0) parts.push(`${res.deletesApplied} delete${res.deletesApplied === 1 ? '' : 's'}`);
      const summary = parts.length > 0 ? `Applied: ${parts.join(', ')}` : 'Cache saved to disk';
      showToast(res.failedCount > 0 ? `${summary} (${res.failedCount} failed)` : summary);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to apply changes');
    } finally {
      setApplyingChanges(false);
    }
  }, [applyingChanges, isRecycleBinSelected, selectedFolder, ratingFilter, config.dirSortOrder, loadFolder, refreshTree, refreshUndoCount, showToast]);

  const handleDeleteCurrent = useCallback(async () => {
    const curPhotos = photosRef.current;
    const removedIndex = selectedIndexRef.current;
    const target = curPhotos[removedIndex];
    if (!target || isRecycleBinSelected) return;

    const activeFolder = selectedFolder;
    const key = deleteKey(activeFolder, target.fileName);
    const nextPhotos = curPhotos.filter((p) => p.fileName !== target.fileName);
    // Never jump backwards when deleting — always stay at the same slot (the next image)
    // or clamp to the new final image if deleting the last item in the sequence.
    const nextIndex = nextPhotos.length === 0 ? 0 : Math.min(removedIndex, nextPhotos.length - 1);

    // Synchronously update refs and bump folderReqIdRef so rapid Delete presses and
    // in-flight silent background refreshes can never go backwards or resurrect deleted photos.
    deletedNamesRef.current.add(key);
    folderReqIdRef.current += 1;
    photosRef.current = nextPhotos;
    selectedIndexRef.current = nextIndex;

    const delBucket = Math.max(0, Math.min(5, Math.round(target.rating)));
    setPhotos(nextPhotos);
    setTotalInFolder((t) => Math.max(0, t - 1));
    setRatingCounts((prev) => {
      const next = prev.slice();
      next[delBucket] = Math.max(0, (next[delBucket] ?? 0) - 1);
      return next;
    });
    setSelectedIndex(nextIndex);
    setTreeRoot((prev) => (prev ? updateFolderCount(prev, activeFolder, -1) : prev));

    try {
      const res = await api.deletePhoto(activeFolder, target.fileName);
      setUndoCount((c) => c + 1);
      if (res.staged) {
        setPendingCount((c) => c + 1);
        setPendingDeleteCount((c) => c + 1);
        showToast(`Staged delete for ${target.pendingFileName ?? target.fileName} — click Apply Changes or Backspace`);
      } else {
        setRecycleBinCount((c) => c + 1);
        showToast(`Moved ${target.fileName} to .recycle_bin — press Backspace to undo`);
      }
    } catch (err) {
      deletedNamesRef.current.delete(key);
      setTreeRoot((prev) => (prev ? updateFolderCount(prev, activeFolder, 1) : prev));
      showToast(err instanceof Error ? err.message : 'Failed to delete photo');
      await loadFolder(activeFolder, ratingFilter, target.fileName);
    }
  }, [isRecycleBinSelected, selectedFolder, ratingFilter, loadFolder, showToast]);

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
      if (res.fileName) {
        deletedNamesRef.current.delete(deleteKey(targetFolder, res.fileName));
      }
      setIsRecycleBinSelected(false);
      setSelectedFolder(targetFolder);
      setSelectedRatings([]);
      // Ensure ancestor folders are expanded so the undone photo's folder stays visible in the tree
      if (targetFolder) {
        setExpandedPaths((prev) => {
          const next = new Set(prev);
          next.add('');
          const segs = targetFolder.split('/').filter(Boolean);
          let acc = '';
          for (let i = 0; i < segs.length - 1; i++) {
            acc = acc ? `${acc}/${segs[i]}` : segs[i];
            next.add(acc);
          }
          return next;
        });
      }
      await refreshTree(config.dirSortOrder);
      await loadFolder(targetFolder, 'all', res.fileName);
      if (res.fileName) {
        setScrollTarget({ fileName: res.fileName, tick: Date.now() });
      }

      if (res.action?.type === 'delete') {
        showToast(res.action.recycleId ? `Restored ${res.fileName} from .recycle_bin` : `Unstaged delete for ${res.fileName}`);
      } else if (res.action?.type === 'rename') {
        showToast(`Reverted name on ${res.fileName}`);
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
            deletedNamesRef.current.clear();
            photosRef.current = [];
            selectedIndexRef.current = 0;
            setLoadingPhotos(true);
            setPhotos([]);
            setTotalInFolder(0);
            setDbSizeBytes(0);
            setIsRecycleBinSelected(false);
            setSelectedRatings([]);
            setSelectedIndex(0);
            setExpandedPaths(new Set(['']));
          }
          const root = await refreshTree(saved.dirSortOrder, !pathChanged);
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

      const curPhotos = photosRef.current;
      const curIdx = selectedIndexRef.current;

      if (e.key >= '1' && e.key <= '5' && !e.ctrlKey && !e.metaKey && !e.altKey) {
        if (curPhotos[curIdx]) {
          e.preventDefault();
          handleRatePhoto(curIdx, Number(e.key), true);
        }
        return;
      }

      if (e.key === '0' && !e.ctrlKey && !e.metaKey && !e.altKey) {
        if (curPhotos[curIdx]) {
          e.preventDefault();
          handleRatePhoto(curIdx, 0, false);
        }
        return;
      }

      if (e.key === 'Delete') {
        if (curPhotos[curIdx]) {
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
        setSelectedIndexSync((prev) => Math.min(Math.max(0, photosRef.current.length - 1), prev + 1));
        return;
      }

      if (e.key === 'ArrowLeft') {
        e.preventDefault();
        setSelectedIndexSync((prev) => Math.max(0, prev - 1));
        return;
      }

      if (e.key === 'Enter' && viewMode === 'grid' && curPhotos[curIdx]) {
        e.preventDefault();
        setViewMode('viewer');
        return;
      }

      if (e.key === 'Escape' && viewMode === 'viewer') {
        e.preventDefault();
        setViewMode('grid');
        return;
      }

      if ((e.key === 'v' || e.key === 'V') && !e.ctrlKey && !e.metaKey && curPhotos.length > 0) {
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
    viewMode,
    handleRatePhoto,
    handleDeleteCurrent,
    handleUndo,
    setSelectedIndexSync,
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
        <div className="flex items-center gap-2 min-w-0 shrink-0">
          <span className="font-display font-bold text-[15px] tracking-tight text-[var(--text-primary)] whitespace-nowrap shrink-0">
            PhotoDigest
          </span>
          <span
            className="font-mono text-[11px] font-medium text-[var(--text-muted)] tabular-nums whitespace-nowrap shrink-0"
            title={`PhotoDigest version ${__APP_VERSION__}`}
          >
            v{__APP_VERSION__}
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
              {(dbSizeBytes > 0 || isIndexing) && (
                <>
                  <span aria-hidden="true">·</span>
                  <span
                    className="font-mono tabular-nums whitespace-nowrap shrink-0"
                    title="Per-directory binary cache file (photodigest.cache) size and indexed photo count"
                  >
                    {dbSizeBytes > 0 ? `cache ${formatFileSize(dbSizeBytes)}` : 'indexing'}
                    {(isIndexing || (totalInFolder > 0 && cachedCount < totalInFolder))
                      ? ` (${cachedCount}/${totalInFolder} cached)`
                      : ''}
                  </span>
                </>
              )}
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
                  className={`inline-flex items-center gap-1 px-2 py-1 text-xs rounded transition-colors whitespace-nowrap shrink-0 tabular-nums ${
                    selectedRatings.length === 0
                      ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                      : 'text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  <span>All</span>
                  <span className="font-mono text-[10px] opacity-75">{totalInFolder}</span>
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
                  const count = ratingCounts[item.val] ?? 0;
                  return (
                    <button
                      key={item.val}
                      type="button"
                      onClick={() => handleToggleRatingFilter(item.val)}
                      aria-pressed={active}
                      title={`${getRatingFilterTooltip(item.val)} (${count} photo${count === 1 ? '' : 's'})`}
                      className={`inline-flex items-center gap-1 px-2 py-1 text-xs rounded transition-colors whitespace-nowrap shrink-0 tabular-nums ${
                        active
                          ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                          : 'text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)]'
                      }`}
                    >
                      <span>{item.label}</span>
                      <span className={`font-mono text-[10px] ${count === 0 && !active ? 'opacity-45' : 'opacity-75'}`}>
                        {count}
                      </span>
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
              {!isRecycleBinSelected && pendingCount > 0 && (
                <button
                  type="button"
                  disabled={applyingChanges}
                  onClick={handleApplyChanges}
                  title={`Write pending changes to disk (${pendingRatingCount} rating${pendingRatingCount === 1 ? '' : 's'}, ${pendingRenameCount} rename${pendingRenameCount === 1 ? '' : 's'}, ${pendingDeleteCount} delete${pendingDeleteCount === 1 ? '' : 's'}) and save photodigest.cache`}
                  className="inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-medium rounded-md bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] disabled:opacity-80 transition-colors whitespace-nowrap shrink-0"
                >
                  <Check className="w-3.5 h-3.5" />
                  {applyingChanges ? (
                    <>
                      <span>
                        Applying
                        {applyProgress && applyProgress.total > 0
                          ? ` ${Math.min(applyProgress.done, applyProgress.total)}/${applyProgress.total}`
                          : '…'}
                      </span>
                      {applyCountdownSec !== null && (
                        <span className="font-mono text-[11px] tabular-nums opacity-95">
                          · {applyCountdownSec}s
                        </span>
                      )}
                    </>
                  ) : (
                    <>
                      Apply Changes
                      <span className="font-mono text-[11px] tabular-nums opacity-90">({pendingCount})</span>
                    </>
                  )}
                </button>
              )}

              {undoCount > 0 && (
                <button
                  type="button"
                  onClick={handleUndo}
                  title="Undo last rating, rename, or delete (Backspace)"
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
                  deletedNamesRef.current.delete(deleteKey(restored.folder, restored.fileName));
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
              onPrev={() => setSelectedIndexSync((prev) => Math.max(0, prev - 1))}
              onNext={() => setSelectedIndexSync((prev) => Math.min(Math.max(0, photosRef.current.length - 1), prev + 1))}
              onRate={(r) => handleRatePhoto(selectedIndexRef.current, r, true)}
              onRename={(fileName, nextName) => handleRenamePhoto(fileName, nextName)}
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
                scrollTarget={scrollTarget}
                onSelectIndex={setSelectedIndexSync}
                onOpenViewer={(idx) => {
                  setSelectedIndexSync(idx);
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
          deletedNamesRef.current.clear();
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
