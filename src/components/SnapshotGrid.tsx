import { AlertCircle, FolderOpen, Image as ImageIcon, RefreshCw } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { formatFileSize } from '../api';
import { CachedImageRecord, RatingFilter } from '../types';
import { formatRatingFilterSummary } from '../ratings';
import { PhotoImage } from './PhotoImage';
import { StarRating } from './StarRating';

interface SnapshotGridProps {
  folder: string;
  photos: CachedImageRecord[];
  selectedIndex: number;
  loading: boolean;
  error?: string | null;
  ratingFilter: RatingFilter;
  totalInFolder: number;
  cacheVersion: number;
  scrollTarget?: { fileName: string; tick: number } | null;
  onSelectIndex: (index: number) => void;
  onOpenViewer: (index: number) => void;
  onRatePhoto: (index: number, rating: number) => void;
  onPhotoMetaLoaded?: (fileName: string, meta: CachedImageRecord) => void;
  onClearFilter: () => void;
  onRetry?: () => void;
}

export function SnapshotGrid({
  folder,
  photos,
  selectedIndex,
  loading,
  error,
  ratingFilter,
  totalInFolder,
  cacheVersion,
  scrollTarget,
  onSelectIndex,
  onOpenViewer,
  onRatePhoto,
  onPhotoMetaLoaded,
  onClearFilter,
  onRetry,
}: SnapshotGridProps) {
  const cardRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const [pulseFile, setPulseFile] = useState<string | null>(null);

  useEffect(() => {
    if (!scrollTarget || loading) return;
    const el = cardRefs.current.get(scrollTarget.fileName);
    if (!el) return;
    el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    setPulseFile(scrollTarget.fileName);
    const timer = window.setTimeout(() => {
      setPulseFile((cur) => (cur === scrollTarget.fileName ? null : cur));
    }, 1800);
    return () => window.clearTimeout(timer);
  }, [scrollTarget, loading, photos.length]);
  if (loading) {
    return (
      <div className="p-6 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 2xl:grid-cols-5 gap-5">
        {Array.from({ length: 8 }).map((_, idx) => (
          <div key={idx} className="space-y-2.5">
            <div className="aspect-[4/3] rounded-md bg-[var(--bg-subtle)] animate-pulse" />
            <div className="h-3.5 w-3/4 rounded bg-[var(--bg-subtle)] animate-pulse" />
            <div className="h-3 w-1/2 rounded bg-[var(--bg-subtle)] animate-pulse" />
          </div>
        ))}
      </div>
    );
  }

  if (error) {
    return (
      <div className="flex-1 flex flex-col items-center justify-center p-12 text-center">
        <div className="w-12 h-12 rounded-md bg-[var(--danger-soft)] flex items-center justify-center mb-4">
          <AlertCircle className="w-5 h-5 text-[var(--danger)]" />
        </div>
        <h3 className="text-base font-semibold text-[var(--text-primary)] mb-1">
          Unable to open folder
        </h3>
        <p className="text-xs font-mono text-[var(--text-secondary)] max-w-lg break-words bg-[var(--bg-subtle)] border border-[var(--border-hairline)] rounded-md px-3 py-2 mt-1">
          {error}
        </p>
        {onRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="mt-4 inline-flex items-center gap-1.5 px-4 py-2 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            Retry
          </button>
        )}
      </div>
    );
  }

  if (photos.length === 0) {
    return (
      <div className="flex-1 flex flex-col items-center justify-center p-12 text-center">
        <div className="w-12 h-12 rounded-md bg-[var(--bg-subtle)] flex items-center justify-center mb-4">
          {ratingFilter !== 'all' && totalInFolder > 0 ? (
            <ImageIcon className="w-5 h-5 text-[var(--text-muted)]" />
          ) : (
            <FolderOpen className="w-5 h-5 text-[var(--text-muted)]" />
          )}
        </div>
        <h3 className="text-base font-semibold text-[var(--text-primary)] mb-1">
          {ratingFilter !== 'all' && totalInFolder > 0
            ? 'No matching photos for selected ratings'
            : 'This folder has no photos'}
        </h3>
        <p className="text-sm text-[var(--text-secondary)] max-w-sm">
          {ratingFilter !== 'all' && totalInFolder > 0
            ? `Showing 0 of ${totalInFolder} images in ${folder || 'Library Root'} matching ${formatRatingFilterSummary(
                ratingFilter
                  .split(',')
                  .map((t) => (t === 'unrated' ? 0 : Number(t)))
                  .filter((n) => Number.isFinite(n) && n >= 0 && n <= 5)
              )}.`
            : 'Select another folder from the directory tree on the left, or place JPEG, PNG, or WebP files here.'}
        </p>
        {ratingFilter !== 'all' && totalInFolder > 0 && (
          <button
            type="button"
            onClick={onClearFilter}
            className="mt-4 px-4 py-2 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            Show all {totalInFolder} photos
          </button>
        )}
      </div>
    );
  }

  return (
    <div className="p-6 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 2xl:grid-cols-5 gap-5 content-start">
      {photos.map((photo, index) => {
        const isSelected = index === selectedIndex;
        const isPulsed = pulseFile === photo.fileName;

        return (
          <div
            key={photo.fileName}
            ref={(el) => {
              if (el) {
                cardRefs.current.set(photo.fileName, el);
              } else {
                cardRefs.current.delete(photo.fileName);
              }
            }}
            role="button"
            tabIndex={0}
            onClick={() => onSelectIndex(index)}
            onDoubleClick={() => onOpenViewer(index)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                onOpenViewer(index);
              }
            }}
            className={`group text-left rounded-md overflow-hidden transition-all duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] cursor-pointer border ${
              isPulsed
                ? 'border-[var(--accent)] bg-[var(--accent-soft)]/50 shadow-md ring-2 ring-[var(--accent)]'
                : isSelected
                ? 'border-[var(--accent)] bg-[var(--bg-surface)] shadow-sm ring-1 ring-[var(--accent)]'
                : 'border-[var(--border-hairline)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)]'
            }`}
          >
            <div className="aspect-[4/3] bg-[var(--bg-subtle)] overflow-hidden relative flex items-center justify-center">
              {photo.hasThumb === false ? (
                <div
                  className="w-full h-full bg-[var(--bg-subtle)] flex items-center justify-center text-[var(--text-muted)]/30"
                  aria-label={`Preparing thumbnail for ${photo.pendingFileName ?? photo.fileName}`}
                >
                  <ImageIcon className="w-6 h-6" strokeWidth={1.5} />
                </div>
              ) : (
                <PhotoImage
                  folder={folder}
                  fileName={photo.fileName}
                  variant="small"
                  cacheKey={cacheVersion + photo.modifiedAt}
                  fileSize={photo.fileSize}
                  modifiedAt={photo.modifiedAt}
                  alt={photo.pendingFileName ?? photo.fileName}
                  loading={index < 30 ? 'eager' : 'lazy'}
                  onMetaLoaded={
                    onPhotoMetaLoaded
                      ? (meta) => onPhotoMetaLoaded(photo.fileName, meta)
                      : undefined
                  }
                  className="w-full h-full object-cover transition-transform duration-150 group-hover:scale-[1.015]"
                />
              )}
            </div>

            <div className="px-3 py-2.5 space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <span
                  className="font-mono text-[12px] text-[var(--text-primary)] truncate"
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
                    title="Pending staged changes — click Apply Changes to write to disk"
                    aria-label="Pending changes"
                  />
                )}
              </div>

              <div className="flex items-center justify-between gap-2">
                <StarRating
                  value={photo.rating}
                  size="sm"
                  interactive
                  onChange={(r) => onRatePhoto(index, r)}
                />
                <span className="font-mono text-[11px] text-[var(--text-muted)] tabular-nums whitespace-nowrap shrink-0">
                  {photo.width > 0 ? `${photo.width}×${photo.height}` : formatFileSize(photo.fileSize)}
                </span>
              </div>
            </div>
          </div>
        );
      })}
    </div>
  );
}
