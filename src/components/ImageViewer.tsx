import {
  ChevronLeft,
  ChevronRight,
  Grid,
  Info,
  Trash2,
  Undo2,
  X,
} from 'lucide-react';
import { useEffect } from 'react';
import { api, formatDateShort, formatFileSize, isTauriRuntime } from '../api';
import { CachedImageRecord } from '../types';
import { PhotoImage } from './PhotoImage';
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
  onDelete: () => void;
  onUndo: () => void;
  onBackToGrid: () => void;
  onPhotoMetaLoaded?: (fileName: string, meta: CachedImageRecord) => void;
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
  onDelete,
  onUndo,
  onBackToGrid,
  onPhotoMetaLoaded,
}: ImageViewerProps) {
  const photo = photos[currentIndex];

  // Background preload adjacent images after a brief settle so rapid arrow navigation stays instant
  useEffect(() => {
    const timer = window.setTimeout(() => {
      const offsets = [1, -1];
      offsets.forEach((delta) => {
        const idx = currentIndex + delta;
        const target = photos[idx];
        if (!target) return;
        if (isTauriRuntime()) {
          api
            .resolveImageWithMeta(
              folder,
              target.fileName,
              'view',
              cacheVersion + target.modifiedAt,
              'preload'
            )
            .then((res) => {
              if (res.meta && onPhotoMetaLoaded) {
                onPhotoMetaLoaded(target.fileName, res.meta);
              }
            })
            .catch(() => {});
        } else {
          const img = new Image();
          img.src = api.getImageUrl(folder, target.fileName, 'view', cacheVersion + target.modifiedAt);
        }
      });
    }, 120);
    return () => window.clearTimeout(timer);
  }, [folder, photos, currentIndex, cacheVersion, onPhotoMetaLoaded]);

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

  return (
    <div className="flex-1 flex min-h-0 overflow-hidden bg-[var(--bg-stage)] text-neutral-100">
      {/* Main Viewing Stage */}
      <div className="flex-1 flex flex-col min-w-0 relative">
        <div className="flex-1 relative flex items-center justify-center overflow-hidden p-4 select-none">
          <PhotoImage
            key={`${folder}|${photo.fileName}|${cacheVersion + photo.modifiedAt}`}
            folder={folder}
            fileName={photo.fileName}
            variant="view"
            cacheKey={cacheVersion + photo.modifiedAt}
            alt={photo.fileName}
            loading="eager"
            onMetaLoaded={
              onPhotoMetaLoaded
                ? (meta) => onPhotoMetaLoaded(photo.fileName, meta)
                : undefined
            }
            className="max-w-full max-h-full object-contain rounded-[2px] shadow-2xl"
          />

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
            <span className="font-mono text-xs text-neutral-100 truncate max-w-[260px]" title={photo.fileName}>
              {photo.fileName}
            </span>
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
                  title="Clear rating (key 0)"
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
                  <dd className="font-mono text-neutral-200 truncate text-right" title={photo.fileName}>{photo.fileName}</dd>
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
              <h4 className="text-[11px] font-semibold text-neutral-400">SQLite Disk Cache</h4>
              <dl className="space-y-1.5">
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Cache File</dt>
                  <dd className="font-mono text-neutral-200">image_cache.db</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Preview Edge</dt>
                  <dd className="font-mono text-neutral-200 tabular-nums">{photo.cacheMaxEdge || viewMaxEdge} px</dd>
                </div>
                <div className="flex justify-between gap-2">
                  <dt className="text-neutral-500">Synced</dt>
                  <dd className="font-mono text-neutral-200 text-right">{formatDateShort(photo.updatedAt)}</dd>
                </div>
              </dl>
            </section>
          </div>
        </aside>
      )}
    </div>
  );
}
