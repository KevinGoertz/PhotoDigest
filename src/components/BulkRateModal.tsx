import { Star, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { RATING_GUIDES, RATING_VALUES, formatRatingFilterSummary, getRatingTooltip } from '../ratings';

interface BulkRateModalProps {
  open: boolean;
  folder: string;
  selectedRatings: number[];
  matchedCount: number;
  busy: boolean;
  onClose: () => void;
  onConfirm: (targetRating: number) => Promise<void>;
}

export function BulkRateModal({
  open,
  folder,
  selectedRatings,
  matchedCount,
  busy,
  onClose,
  onConfirm,
}: BulkRateModalProps) {
  const [targetRating, setTargetRating] = useState<number>(1);

  useEffect(() => {
    if (open) {
      setTargetRating(1);
    }
  }, [open]);

  if (!open) return null;

  const filterSummary = formatRatingFilterSummary(selectedRatings);
  const folderLabel = folder ? folder.split('/').join(' / ') : 'Library Root';
  const chosenGuide = RATING_GUIDES[targetRating];

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-[2px] p-4"
      role="dialog"
      aria-modal="true"
      aria-label="Bulk Set Rating"
      onClick={() => {
        if (!busy) onClose();
      }}
    >
      <div
        className="w-full max-w-lg rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-5 h-13 flex items-center justify-between border-b border-[var(--border-hairline)]">
          <h2 className="text-sm font-semibold font-display">Set Rating for Matching Photos</h2>
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            className="p-1.5 rounded-md text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-40 transition-colors"
            aria-label="Close bulk rate dialog"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="p-5 space-y-4">
          <p className="text-xs text-[var(--text-secondary)] leading-relaxed">
            Apply a rating to all{' '}
            <span className="font-mono font-medium text-[var(--text-primary)] tabular-nums">
              {matchedCount} photo{matchedCount === 1 ? '' : 's'}
            </span>{' '}
            in <span className="font-mono text-[var(--text-primary)]">{folderLabel}</span>{' '}
            matching <span className="font-medium text-[var(--text-primary)]">{filterSummary}</span>.
          </p>

          <div className="space-y-1.5" role="radiogroup" aria-label="Target rating">
            {RATING_VALUES.map((val) => {
              const guide = RATING_GUIDES[val];
              const active = targetRating === val;
              return (
                <button
                  key={val}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  title={getRatingTooltip(val)}
                  onClick={() => setTargetRating(val)}
                  className={`w-full px-3 py-2 rounded-md border text-left transition-colors flex items-start gap-3 ${
                    active
                      ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                      : 'border-[var(--border-hairline)] bg-[var(--bg-canvas)] hover:border-[var(--border-strong)]'
                  }`}
                >
                  <div className="flex items-center gap-0.5 shrink-0 pt-0.5 min-w-[82px]">
                    {val === 0 ? (
                      <span className="font-mono text-[11px] font-medium text-[var(--text-muted)]">
                        Unrated
                      </span>
                    ) : (
                      [1, 2, 3, 4, 5].map((s) => (
                        <Star
                          key={s}
                          className={`w-3.5 h-3.5 ${
                            s <= val
                              ? 'fill-[var(--star-active)] text-[var(--star-active)]'
                              : 'text-[var(--star-inactive)]'
                          }`}
                          strokeWidth={1.75}
                        />
                      ))
                    )}
                  </div>
                  <span className="text-xs text-[var(--text-secondary)] leading-snug">
                    <span className="font-medium text-[var(--text-primary)]">{guide.label}:</span>{' '}
                    {guide.description}
                  </span>
                </button>
              );
            })}
          </div>

          <div className="px-3 py-2 rounded-md bg-[var(--bg-subtle)] border border-[var(--border-hairline)] text-[11px] text-[var(--text-secondary)] leading-relaxed">
            This sets the star rating on all {matchedCount} matching photo{matchedCount === 1 ? '' : 's'} in
            memory immediately. Click <span className="font-medium text-[var(--text-primary)]">Apply Changes</span>{' '}
            to write EXIF &amp; XMP tags and save <span className="font-mono">photodigest.cache</span> to disk.
          </div>
        </div>

        <div className="px-5 py-3 border-t border-[var(--border-hairline)] bg-[var(--bg-canvas)] flex items-center justify-end gap-2">
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            className="px-3.5 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-50 transition-colors"
          >
            Cancel
          </button>
          <button
            type="button"
            disabled={busy || matchedCount === 0}
            onClick={() => void onConfirm(targetRating)}
            className="px-3.5 py-1.5 text-xs font-medium rounded-md bg-[var(--accent)] text-white hover:bg-[var(--accent-hover)] disabled:opacity-50 transition-colors whitespace-nowrap"
          >
            {busy
              ? `Updating ${matchedCount} photo${matchedCount === 1 ? '' : 's'}…`
              : `Set ${chosenGuide.shortLabel} on ${matchedCount} Photo${matchedCount === 1 ? '' : 's'}`}
          </button>
        </div>
      </div>
    </div>
  );
}
