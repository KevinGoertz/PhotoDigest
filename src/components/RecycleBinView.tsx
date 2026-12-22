import { RotateCcw, Trash2 } from 'lucide-react';
import { useState } from 'react';
import { api, formatDateShort, formatFileSize } from '../api';
import { RecycleBinEntry } from '../types';
import { StarRating } from './StarRating';

interface RecycleBinViewProps {
  items: RecycleBinEntry[];
  loading: boolean;
  onRestore: (recycleId: string) => void;
  onDeletePermanently: (recycleId: string) => void;
  onEmptyBin: () => void;
}

export function RecycleBinView({
  items,
  loading,
  onRestore,
  onDeletePermanently,
  onEmptyBin,
}: RecycleBinViewProps) {
  const [confirmEmpty, setConfirmEmpty] = useState(false);

  if (loading) {
    return (
      <div className="p-6 space-y-3">
        {[1, 2, 3].map((i) => (
          <div key={i} className="h-20 rounded-md bg-[var(--bg-subtle)] animate-pulse" />
        ))}
      </div>
    );
  }

  return (
    <div className="flex-1 flex flex-col min-h-0">
      <div className="px-6 py-4 border-b border-[var(--border-hairline)] flex flex-wrap items-center justify-between gap-4 bg-[var(--bg-surface)]">
        <div>
          <h2 className="text-base font-semibold text-[var(--text-primary)]">Library Recycle Bin</h2>
          <p className="text-xs text-[var(--text-secondary)] mt-0.5">
            Deleted images are stored in <span className="font-mono">.recycle_bin/</span> at the top of your library so you can restore them anytime.
          </p>
        </div>

        {items.length > 0 && (
          <div className="flex items-center gap-2 shrink-0">
            {confirmEmpty ? (
              <>
                <span className="text-xs text-[var(--danger)] font-medium">
                  Permanently erase {items.length} file{items.length === 1 ? '' : 's'}?
                </span>
                <button
                  type="button"
                  onClick={() => {
                    onEmptyBin();
                    setConfirmEmpty(false);
                  }}
                  className="px-3 py-1.5 text-xs font-medium rounded-md bg-[var(--danger)] text-white hover:bg-[var(--danger-hover)] transition-colors whitespace-nowrap"
                >
                  Confirm Empty
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmEmpty(false)}
                  className="px-3 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] text-[var(--text-secondary)] hover:bg-[var(--bg-subtle)] transition-colors whitespace-nowrap"
                >
                  Cancel
                </button>
              </>
            ) : (
              <button
                type="button"
                onClick={() => setConfirmEmpty(true)}
                className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] text-[var(--danger)] hover:bg-[var(--danger-soft)] transition-colors whitespace-nowrap"
              >
                <Trash2 className="w-3.5 h-3.5" />
                Empty Recycle Bin
              </button>
            )}
          </div>
        )}
      </div>

      {items.length === 0 ? (
        <div className="flex-1 flex flex-col items-center justify-center p-12 text-center">
          <div className="w-12 h-12 rounded-md bg-[var(--bg-subtle)] flex items-center justify-center mb-4">
            <Trash2 className="w-5 h-5 text-[var(--text-muted)]" />
          </div>
          <h3 className="text-base font-semibold text-[var(--text-primary)] mb-1">Recycle Bin is empty</h3>
          <p className="text-sm text-[var(--text-secondary)] max-w-sm">
            Press <span className="font-mono text-xs px-1.5 py-0.5 rounded bg-[var(--bg-subtle)] text-[var(--text-primary)]">Del</span> while reviewing photos to safely move them here instead of deleting permanently.
          </p>
        </div>
      ) : (
        <div className="flex-1 overflow-y-auto divide-y divide-[var(--border-hairline)]">
          {items.map((item) => (
            <div
              key={item.recycleId}
              className="px-6 py-3 flex items-center gap-4 hover:bg-[var(--bg-surface)] transition-colors"
            >
              <div className="w-20 h-14 rounded overflow-hidden bg-[var(--bg-subtle)] shrink-0 border border-[var(--border-hairline)]">
                <img
                  src={api.getRecycleBinImageUrl(item.recycleId)}
                  alt={item.originalFileName}
                  referrerPolicy="no-referrer"
                  className="w-full h-full object-cover"
                />
              </div>

              <div className="min-w-0 flex-1 space-y-1">
                <div className="flex items-center gap-2.5">
                  <span className="font-mono text-sm text-[var(--text-primary)] truncate">
                    {item.originalFileName}
                  </span>
                  {item.previousRating > 0 && <StarRating value={item.previousRating} size="sm" />}
                </div>
                <div className="flex flex-wrap items-center gap-1.5 text-xs text-[var(--text-muted)] font-mono">
                  <span className="truncate">{item.originalFolder || 'Library Root'}</span>
                  <span aria-hidden="true">·</span>
                  <span>{formatFileSize(item.fileSize)}</span>
                  <span aria-hidden="true">·</span>
                  <span>Deleted {formatDateShort(item.deletedAt)}</span>
                </div>
              </div>

              <div className="flex items-center gap-2 shrink-0">
                <button
                  type="button"
                  onClick={() => onRestore(item.recycleId)}
                  className="inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-md border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:border-[var(--accent)] hover:text-[var(--accent)] transition-colors whitespace-nowrap"
                >
                  <RotateCcw className="w-3.5 h-3.5" />
                  Restore
                </button>
                <button
                  type="button"
                  onClick={() => onDeletePermanently(item.recycleId)}
                  title="Delete permanently"
                  className="p-1.5 rounded-md text-[var(--text-muted)] hover:text-[var(--danger)] hover:bg-[var(--danger-soft)] transition-colors"
                >
                  <Trash2 className="w-4 h-4" />
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
