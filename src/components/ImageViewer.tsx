import {
  Check,
  ChevronLeft,
  ChevronRight,
  Grid,
  ImageOff,
  Info,
  Pencil,
  Trash2,
  Undo2,
  X,
} from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api, formatDateShort, formatFileSize, isTauriRuntime } from '../api';
import { CachedImageRecord } from '../types';
import { getRatingTooltip } from '../ratings';
import { StarRating } from './StarRating';

interface ImageViewerProps {
  folder: string;
  photos: CachedImageRecord[];
  currentIndex: number;
  cacheVersion: number;
  showExif: boolean;
  canUndo: boolean;
  viewMaxEdge: number;
  onToggleExif: () => void;
  onPrev: () => void;
  onNext: () => void;
  onRate: (rating: number) => void;
  onRename?: (fileName: string, newFileName: string) => Promise<void> | void;
  onDelete: () => void;
  onUndo: () => void;
  onBackToGrid: () => void;
  onPhotoMetaLoaded?: (fileName: string, meta: CachedImageRecord) => void;
}

interface DisplayedFrame {
  folder: string;
  key: string;
  src: string;
  alt: string;
}

export function ImageViewer({
  folder,
  photos,
  currentIndex,
  cacheVersion,
  showExif,
  canUndo,
  viewMaxEdge,
  onToggleExif,
  onPrev,
  onNext,
  onRate,
  onRename,
  onDelete,
  onUndo,
  onBackToGrid,
  onPhotoMetaLoaded,
}: ImageViewerProps) {
  const photo = photos[currentIndex];
  const isTauri = isTauriRuntime();
  const photoFileName = photo?.fileName ?? '';
  const photoFileSize = photo?.fileSize;
  const photoModifiedAt = photo?.modifiedAt ?? 0;
  const photoIsUncached = Boolean(photo && photo.updatedAt === 0);
  const targetCacheKey = photo ? cacheVersion + photoModifiedAt : 0;
  const targetUrl = photo
    ? api.getBinaryImageUrl(folder, photoFileName, 'view', targetCacheKey, photoFileSize, photoModifiedAt)
    : '';
  const targetKey = targetUrl;

  const onMetaLoadedRef = useRef(onPhotoMetaLoaded);
  onMetaLoadedRef.current = onPhotoMetaLoaded;

  const syncHit = targetUrl && (!isTauri || api.isImageUrlLoaded(targetUrl)) ? targetUrl : null;

  const [displayed, setDisplayed] = useState<DisplayedFrame | null>(null);
  const [loadedKey, setLoadedKey] = useState<string>('');
  const [loadingSlow, setLoadingSlow] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState('');
  const [renamingBusy, setRenamingBusy] = useState(false);

  useEffect(() => {
    setEditingName(false);
  }, [photoFileName]);

  const photosRef = useRef(photos);
  photosRef.current = photos;

  // Load the active image via raw binary stream (`pdimg://` in Tauri) without ever flashing
  // a blank/black screen: keep showing the previous frame until the next bitmap is decoded.
  useEffect(() => {
    if (!photoFileName || !targetUrl) return;
    let cancelled = false;
    setLoadError(null);

    if (syncHit) {
      setLoadingSlow(false);
      setLoadedKey(targetKey);
      setDisplayed((prev) =>
        prev?.key === targetKey && prev.src === syncHit
          ? prev
          : { folder, key: targetKey, src: syncHit, alt: photoFileName }
      );
      return;
    }

    const loadStartMs = performance.now();
    const slowTimer = window.setTimeout(() => {
      if (!cancelled) setLoadingSlow(true);
    }, 180);

    const preImg = new Image();
    preImg.decoding = 'async';
    preImg.src = targetUrl;

    const finalizeSuccess = () => {
      if (cancelled) return;
      window.clearTimeout(slowTimer);
      const elapsedMs = Math.round(performance.now() - loadStartMs);
      if (isTauri && elapsedMs >= 250) {
        void api.logPerfEvent(
          'ui.viewer_slow',
          `status=ok folder=${JSON.stringify(folder)} file=${JSON.stringify(photoFileName)} uncached=${photoIsUncached} ms=${elapsedMs}`
        );
      }
      api.markImageUrlLoaded(targetUrl);
      setLoadedKey(targetKey);
      setDisplayed({ folder, key: targetKey, src: targetUrl, alt: photoFileName });
      setLoadingSlow(false);
    };

    const finalizeError = () => {
      if (cancelled) return;
      window.clearTimeout(slowTimer);
      if (isTauri) {
        const elapsedMs = Math.round(performance.now() - loadStartMs);
        void api.logPerfEvent(
          'ui.viewer_slow',
          `status=error folder=${JSON.stringify(folder)} file=${JSON.stringify(photoFileName)} uncached=${photoIsUncached} ms=${elapsedMs}`
        );
      }
      setLoadingSlow(false);
      setLoadError('Unable to load image');
    };

    if (typeof preImg.decode === 'function') {
      preImg.decode().then(finalizeSuccess, () => {
        if (preImg.complete && preImg.naturalWidth > 0) {
          finalizeSuccess();
        } else {
          finalizeError();
        }
      });
    } else {
      preImg.onload = finalizeSuccess;
      preImg.onerror = finalizeError;
    }

    return () => {
      cancelled = true;
      window.clearTimeout(slowTimer);
      preImg.onload = null;
      preImg.onerror = null;
    };
  }, [folder, photoFileName, targetUrl, targetKey, syncHit]);

  // Non-blocking EXIF/rating hydration for uncached photos only (`updatedAt === 0`).
  // Cached photos already have full metadata from `list_folder_photos` (zero extra IPC).
  useEffect(() => {
    if (!isTauri || !photoFileName || !photoIsUncached) return;
    let cancelled = false;
    api
      .getPhotoMeta(folder, photoFileName)
      .then((meta) => {
        if (!cancelled && meta && onMetaLoadedRef.current) {
          onMetaLoadedRef.current(photoFileName, meta);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [isTauri, folder, photoFileName, photoIsUncached]);

  // Background preload neighbors sequentially AFTER the active photo finishes loading
  // so uncached SMB folders never get flooded with parallel raw image reads.
  useEffect(() => {
    if (!photoFileName || !targetKey || loadedKey !== targetKey) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      const list = photosRef.current;
      const offsets = [1, 2, -1];
      const candidates = offsets
        .map((delta) => list[currentIndex + delta])
        .filter((t): t is CachedImageRecord => Boolean(t));

      const preloadNext = async () => {
        for (const target of candidates) {
          if (cancelled) return;
          const targetKeyOffset = cacheVersion + target.modifiedAt;
          const url = api.getBinaryImageUrl(
            folder,
            target.fileName,
            'view',
            targetKeyOffset,
            target.fileSize,
            target.modifiedAt
          );
          if (api.isImageUrlLoaded(url)) continue;
          await new Promise<void>((resolve) => {
            const img = new Image();
            img.decoding = 'async';
            const done = () => {
              img.onload = null;
              img.onerror = null;
              resolve();
            };
            img.src = url;
            if (typeof img.decode === 'function') {
              img.decode().then(
                () => {
                  if (!cancelled) api.markImageUrlLoaded(url);
                  done();
                },
                () => done()
              );
            } else {
              img.onload = () => {
                if (!cancelled) api.markImageUrlLoaded(url);
                done();
              };
              img.onerror = done;
            }
          });
        }
      };

      void preloadNext();
    }, 80);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [folder, photoFileName, currentIndex, cacheVersion, loadedKey, targetKey]);

  if (!photo) {
    return (
      <div className="flex-1 flex flex-col items-center justify-center p-12 text-center bg-[var(--bg-stage)] text-neutral-300">
        <p className="text-base font-medium mb-1">No photo selected</p>
        <p className="text-sm text-neutral-400 mb-4">Return to the grid or pick another folder to continue reviewing.</p>
        <button
          type="button"
          onClick={onBackToGrid}
          className="inline-flex items-center gap-1.5 px-4 py-2 text-xs font-medium rounded-md bg-neutral-800 hover:bg-neutral-700 text-neutral-100 transition-colors"
        >
          <Grid className="w-3.5 h-3.5" />
          Back to Grid
        </button>
      </div>
    );
  }

  const exif = photo.exif;
  const activeFrame =
    syncHit !== null
      ? { src: syncHit, alt: photo.fileName, isStale: false }
      : displayed && displayed.folder === folder
      ? { src: displayed.src, alt: displayed.alt, isStale: displayed.key !== targetKey }
      : null;

  return (
    <div className="flex-1 flex min-h-0 overflow-hidden bg-[var(--bg-stage)] text-neutral-100">
      {/* Main Viewing Stage */}
      <div className="flex-1 flex flex-col min-w-0 relative">
        <div className="flex-1 relative flex items-center justify-center overflow-hidden p-4 select-none">
          {loadingSlow && !loadError && (
            <div
              className="absolute top-0 left-0 right-0 h-[2px] bg-white/10 overflow-hidden pointer-events-none z-10"
              aria-hidden="true"
            >
              <div className="h-full w-1/3 bg-[var(--accent)] animate-pulse" />
            </div>
          )}

          {activeFrame ? (
            <img
              src={activeFrame.src}
              alt={activeFrame.alt}
              decoding="async"
              referrerPolicy="no-referrer"
              onLoad={() => api.markImageUrlLoaded(activeFrame.src)}
              onError={() => {
                if (!activeFrame.isStale) setLoadError('Unable to load image');
              }}
              className="max-w-full max-h-full object-contain rounded-[2px] shadow-2xl"
            />
          ) : loadError ? (
            <div className="flex flex-col items-center justify-center gap-2 text-neutral-400 p-6 text-center">
              <ImageOff className="w-6 h-6 opacity-70" />
              <span className="text-xs font-mono max-w-md break-words">{loadError}</span>
            </div>
          ) : (
            <div
              className="w-full max-w-2xl aspect-[3/2] rounded-[2px] bg-white/5 animate-pulse"
              aria-label={`Loading ${photo.fileName}`}
            />
          )}

          {loadError && activeFrame && (
            <div className="absolute bottom-3 left-1/2 -translate-x-1/2 px-3 py-1.5 rounded-md bg-black/75 border border-white/10 text-[11px] font-mono text-red-300 backdrop-blur-sm max-w-md truncate">
              {photo.fileName}: {loadError}
            </div>
          )}

          {/* Prev Button */}
          <button
            type="button"
            onClick={onPrev}
            disabled={currentIndex <= 0}
            aria-label="Previous photo (Left arrow)"
            className="absolute left-3 top-1/2 -translate-y-1/2 w-10 h-10 rounded-md bg-black/45 hover:bg-black/70 text-white/90 disabled:opacity-20 disabled:pointer-events-none flex items-center justify-center transition-colors backdrop-blur-sm"
          >
            <ChevronLeft className="w-5 h-5" />
          </button>

          {/* Next Button */}
          <button
            type="button"
            onClick={onNext}
            disabled={currentIndex >= photos.length - 1}
            aria-label="Next photo (Right arrow)"
            className="absolute right-3 top-1/2 -translate-y-1/2 w-10 h-10 rounded-md bg-black/45 hover:bg-black/70 text-white/90 disabled:opacity-20 disabled:pointer-events-none flex items-center justify-center transition-colors backdrop-blur-sm"
          >
            <ChevronRight className="w-5 h-5" />
          </button>
        </div>

        {/* Minimal Action & Keyboard Hint Strip */}
        <div className="border-t border-white/10 bg-black/60 px-4 py-2.5 flex flex-wrap items-center justify-between gap-4 backdrop-blur-sm">
          <div className="flex items-center gap-3 min-w-0">
            <span className="font-mono text-xs text-neutral-400 tabular-nums whitespace-nowrap shrink-0">
              {currentIndex + 1} / {photos.length}
            </span>
            <span className="text-neutral-600" aria-hidden="true">·</span>
            {editingName && onRename ? (
              <form
                onSubmit={async (e) => {
                  e.preventDefault();
                  const nextName = nameDraft.trim();
                  if (!nextName || nextName === (photo.pendingFileName ?? photo.fileName)) {
                    setEditingName(false);
                    return;
                  }
                  setRenamingBusy(true);
                  try {
                    await onRename(photo.fileName, nextName);
                    setEditingName(false);
                  } catch {
                    // toast shown by parent
                  } finally {
                    setRenamingBusy(false);
                  }
                }}
                className="flex items-center gap-1.5"
              >
                <input
                  type="text"
                  autoFocus
                  value={nameDraft}
                  disabled={renamingBusy}
                  onChange={(e) => setNameDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') {
                      e.stopPropagation();
                      setEditingName(false);
                    }
                  }}
                  aria-label="New file name"
                  className="font-mono text-xs px-2 py-1 rounded bg-white/10 border border-white/20 text-white focus:outline-none focus:ring-1 focus:ring-[var(--accent)] w-52"
                />
                <button
                  type="submit"
                  disabled={renamingBusy}
                  className="p-1 rounded bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] disabled:opacity-50"
                  title="Stage rename"
                >
                  <Check className="w-3 h-3" />
                </button>
                <button
                  type="button"
                  onClick={() => setEditingName(false)}
                  className="p-1 rounded text-neutral-400 hover:text-white hover:bg-white/10"
                  title="Cancel rename"
                >
                  <X className="w-3 h-3" />
                </button>
              </form>
            ) : (
              <div className="flex items-center gap-1.5 min-w-0">
                <span
                  className="font-mono text-xs text-neutral-100 truncate max-w-[260px]"
                  title={
                    photo.pendingFileName
                      ? `Pending rename: ${photo.fileName} → ${photo.pendingFileName}`
                      : photo.fileName
                  }
                >
                  {photo.pendingFileName ?? photo.fileName}
                </span>
                {(photo.pendingRating !== undefined || photo.pendingFileName !== undefined) && (
                  <span
                    className="w-1.5 h-1.5 rounded-full bg-amber-400 shrink-0"
                    title="Pending staged changes — click Apply Changes to save to disk"
                  />
                )}
                {onRename && (
                  <button
                    type="button"
                    onClick={() => {
                      setNameDraft(photo.pendingFileName ?? photo.fileName);
                      setEditingName(true);
                    }}
                    title="Stage filename rename"
                    className="p-1 rounded text-neutral-400 hover:text-white hover:bg-white/10 transition-colors shrink-0"
                  >
                    <Pencil className="w-3 h-3" />
                  </button>
                )}
              </div>
            )}
            <span className="hidden md:inline text-neutral-600" aria-hidden="true">·</span>
            <span className="hidden md:inline font-mono text-[11px] text-neutral-400 tabular-nums whitespace-nowrap shrink-0">
              {photo.width > 0 ? `${photo.width}×${photo.height}` : formatFileSize(photo.fileSize)}
            </span>
          </div>

          <div className="flex items-center gap-3 shrink-0">
            <div className="flex items-center gap-1.5 pr-3 border-r border-white/10">
              <StarRating value={photo.rating} size="md" interactive inverted onChange={onRate} />
              {photo.rating > 0 && (
                <button
                  type="button"
                  onClick={() => onRate(0)}
                  title={getRatingTooltip(0, { includeShortcut: true })}
                  className="ml-1 text-[11px] text-neutral-400 hover:text-neutral-200 px-1 py-0.5 rounded transition-colors whitespace-nowrap"
                >
                  Clear
                </button>
              )}
            </div>

            {canUndo && (
              <button
                type="button"
                onClick={onUndo}
                title="Undo last rating or delete (Backspace)"
                className="inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium rounded-md text-neutral-200 hover:bg-white/10 transition-colors whitespace-nowrap"
              >
                <Undo2 className="w-3.5 h-3.5" />
                Undo
              </button>
            )}

            <button
              type="button"
              onClick={onDelete}
              title="Move to Recycle Bin (Delete)"
              className="inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium rounded-md text-red-400 hover:bg-red-500/15 transition-colors whitespace-nowrap"
            >
              <Trash2 className="w-3.5 h-3.5" />
              Delete
            </button>

            <button
              type="button"
              onClick={onToggleExif}
              title="Toggle EXIF & XMP inspector (I)"
              className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium rounded-md transition-colors whitespace-nowrap ${
                showExif ? 'bg-white/15 text-white' : 'text-neutral-300 hover:bg-white/10'
              }`}
            >
              <Info className="w-3.5 h-3.5" />
              EXIF
            </button>
          </div>
        </div>

        <div className="bg-black/80 px-4 py-1.5 flex items-center justify-center gap-4 text-[11px] text-neutral-400 font-mono border-t border-white/5 overflow-x-auto whitespace-nowrap">
          <span>1–5 Rate &amp; Next</span>
          <span aria-hidden="true">·</span>
          <span>0 Clear</span>
          <span aria-hidden="true">·</span>
          <span>Del Recycle Bin</span>
          <span aria-hidden="true">·</span>
          <span>← / → Navigate</span>
          <span aria-hidden="true">·</span>
          <span>Backspace Undo</span>
          <span aria-hidden="true">·</span>
          <span>Esc Grid</span>
        </div>
      </div>

      {/* Collapsible EXIF / XMP Inspector Panel */}
      {showExif && (
        <aside className="w-72 shrink-0 border-l border-white/10 bg-[#15171B] text-neutral-200 flex flex-col overflow-y-auto">
          <div className="px-4 h-11 flex items-center justify-between border-b border-white/10">
            <span className="text-xs font-semibold tracking-wide text-neutral-300">Metadata Inspector</span>
            <button
              type="button"
              onClick={onToggleExif}
              className="p-1 rounded text-neutral-400 hover:text-white hover:bg-white/10"
              aria-label="Close inspector"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>

          <div className="p-4 space-y-5 text-xs">
            <section className="space-y-2">
              <h4 className="text-[11px] font-semibold text-neutral-400">File</h4>
              <dl className="space-y-1.5">
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Name</dt>
                  <dd
                    className="font-mono text-neutral-200 truncate text-right"
                    title={photo.pendingFileName ? `${photo.fileName} → ${photo.pendingFileName}` : photo.fileName}
                  >
                    {photo.pendingFileName ?? photo.fileName}
                  </dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Dimensions</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{photo.width} × {photo.height}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">File Size</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{formatFileSize(photo.fileSize)}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Date Taken</dt>
                  <dd className="font-mono text-neutral-200 text-right">{formatDateShort(photo.dateTaken)}</dd>
                </div>
              </dl>
            </section>

            <section className="space-y-2 pt-4 border-t border-white/10">
              <h4 className="text-[11px] font-semibold text-neutral-400">Windows &amp; XMP Rating Tags</h4>
              <dl className="space-y-1.5">
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">EXIF:Rating</dt>
                  <dd className="font-mono text-amber-400 tabular-nums">{exif.exifRating ?? exif.rating} / 5</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">RatingPercent</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{exif.ratingPercent}%</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">XMP:Rating</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{exif.xmpRating ?? exif.rating}</dd>
                </div>
              </dl>
            </section>

            <section className="space-y-2 pt-4 border-t border-white/10">
              <h4 className="text-[11px] font-semibold text-neutral-400">Camera &amp; Exposure</h4>
              <dl className="space-y-1.5">
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Camera</dt>
                  <dd className="text-neutral-200 text-right truncate">{exif.model || 'Unknown'}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Lens</dt>
                  <dd className="text-neutral-200 text-right truncate" title={exif.lensModel}>{exif.lensModel || '—'}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Focal Length</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{exif.focalLength ? `${exif.focalLength}mm` : '—'}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Aperture</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{exif.fNumber ? `f/${exif.fNumber}` : '—'}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Shutter</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{exif.exposureTime || '—'}</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">ISO</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{exif.iso ?? '—'}</dd>
                </div>
              </dl>
            </section>

            <section className="space-y-2 pt-4 border-t border-white/10">
              <h4 className="text-[11px] font-semibold text-neutral-400">Binary Disk Cache</h4>
              <dl className="space-y-1.5">
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Cache File</dt>
                  <dd className="font-mono text-neutral-200">photodigest.cache</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Preview Edge</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{photo.cacheMaxEdge || viewMaxEdge} px</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Synced</dt>
                  <dd className="font-mono text-neutral-200 text-right">{photo.updatedAt > 0 ? formatDateShort(photo.updatedAt) : 'Pending'}</dd>
                </div>
              </dl>
            </section>
          </div>
        </aside>
      )}
    </div>
  );
}
