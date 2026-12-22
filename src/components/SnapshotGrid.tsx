import { FolderOpen, Image as ImageIcon } from 'lucide-react';
import { formatFileSize } from '../api';
import { CachedImageRecord, RatingFilter } from '../types';
import { PhotoImage } from './PhotoImage';
import { StarRating } from './StarRating';

interface SnapshotGridProps {
  folder: string;
  photos: CachedImageRecord[];
  selectedIndex: number;
  loading: boolean;
  ratingFilter: RatingFilter;
  totalInFolder: number;
  cacheVersion: number;
  onSelectIndex: (index: number) => void;
  onOpenViewer: (index: number) => void;
  onRatePhoto: (index: number, rating: number) => void;
  onClearFilter: () => void;
}

export function SnapshotGrid({
  folder,
  photos,
  selectedIndex,
  loading,
  ratingFilter,
  totalInFolder,
  cacheVersion,
  onSelectIndex,
  onOpenViewer,
  onRatePhoto,
  onClearFilter,
}: SnapshotGridProps) {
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
            ? 'No matching photos for this rating'
            : 'This folder has no photos'}
        </h3>
        <p className="text-sm text-[var(--text-secondary)] max-w-sm">
          {ratingFilter !== 'all' && totalInFolder > 0
            ? `Showing 0 of ${totalInFolder} images in ${folder || 'Library Root'}. Reset the rating filter to view all photos.`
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

        return (
          <div
            key={photo.fileName}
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
            className={`group text-left rounded-md overflow-hidden transition-all duration-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] cursor-pointer border ${
              isSelected
                ? 'border-[var(--accent)] bg-[var(--bg-surface)] shadow-sm ring-1 ring-[var(--accent)]'
                : 'border-[var(--border-hairline)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)]'
            }`}
          >
            <div className="aspect-[4/3] bg-[var(--bg-subtle)] overflow-hidden relative flex items-center justify-center">
              <PhotoImage
                folder={folder}
                fileName={photo.fileName}
                variant="small"
                cacheKey={cacheVersion + photo.modifiedAt}
                alt={photo.fileName}
                loading="lazy"
                className="w-full h-full object-cover transition-transform duration-150 group-hover:scale-[1.015]"
              />
            </div>

            <div className="px-3 py-2.5 space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <span
                  className="font-mono text-[12px] text-[var(--text-primary)] truncate"
                  title={photo.fileName}
                >
                  {photo.fileName}
                </span>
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
