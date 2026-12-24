import { Star } from 'lucide-react';
import { getRatingTooltip } from '../ratings';

interface StarRatingProps {
  value: number;
  size?: 'sm' | 'md' | 'lg';
  interactive?: boolean;
  onChange?: (rating: number) => void;
  inverted?: boolean;
}

export function StarRating({
  value,
  size = 'sm',
  interactive = false,
  onChange,
  inverted = false,
}: StarRatingProps) {
  const iconClass = size === 'lg' ? 'w-5 h-5' : size === 'md' ? 'w-4 h-4' : 'w-3.5 h-3.5';

  return (
    <div
      className="inline-flex items-center gap-0.5 shrink-0"
      role={interactive ? 'group' : 'img'}
      aria-label={`Rating: ${value} out of 5 stars`}
      title={!interactive ? getRatingTooltip(value) : undefined}
    >
      {[1, 2, 3, 4, 5].map((star) => {
        const filled = star <= value;
        if (!interactive) {
          return (
            <Star
              key={star}
              className={`${iconClass} ${
                filled
                  ? 'fill-[var(--star-active)] text-[var(--star-active)]'
                  : inverted
                  ? 'text-neutral-600'
                  : 'text-[var(--star-inactive)]'
              }`}
              strokeWidth={1.75}
            />
          );
        }

        return (
          <button
            key={star}
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onChange?.(star);
            }}
            title={getRatingTooltip(star, { includeShortcut: true })}
            className="p-0.5 rounded transition-transform duration-100 hover:scale-110 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
          >
            <Star
              className={`${iconClass} transition-colors duration-100 ${
                filled
                  ? 'fill-[var(--star-active)] text-[var(--star-active)]'
                  : inverted
                  ? 'text-neutral-500 hover:text-neutral-300'
                  : 'text-[var(--star-inactive)] hover:text-[var(--text-secondary)]'
              }`}
              strokeWidth={1.75}
            />
          </button>
        );
      })}
    </div>
  );
}
