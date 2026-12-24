export interface RatingGuide {
  value: number;
  label: string;
  shortLabel: string;
  description: string;
}

export const RATING_GUIDES: Record<number, RatingGuide> = {
  0: {
    value: 0,
    label: 'Unrated (0)',
    shortLabel: 'Unrated',
    description: 'Has not been ranked yet.',
  },
  1: {
    value: 1,
    label: '1 Star',
    shortLabel: '1★',
    description: 'Candidates to delete.',
  },
  2: {
    value: 2,
    label: '2 Stars',
    shortLabel: '2★',
    description:
      'Photos worth saving for the event, not for slideshows (e.g., pictures of people who are not close friends or family).',
  },
  3: {
    value: 3,
    label: '3 Stars',
    shortLabel: '3★',
    description:
      'Good photos to view when recollecting the trip or event; slideshow candidates, not for printing.',
  },
  4: {
    value: 4,
    label: '4 Stars',
    shortLabel: '4★',
    description:
      'Very good photos to share on social media or with family and friends; part of any slideshow and possible prints (a handful per event).',
  },
  5: {
    value: 5,
    label: '5 Stars',
    shortLabel: '5★',
    description:
      'Absolute best-of-the-best photos; candidates to print out and frame (rare — most folders will not have any).',
  },
};

export const RATING_VALUES = [0, 1, 2, 3, 4, 5] as const;

export function getRatingTooltip(value: number, opts?: { includeShortcut?: boolean }): string {
  const guide = RATING_GUIDES[value] ?? RATING_GUIDES[0];
  const base = `${guide.shortLabel}: ${guide.description}`;
  if (opts?.includeShortcut) {
    return `${base} (key ${value})`;
  }
  return base;
}

export function getRatingFilterTooltip(value: number): string {
  const guide = RATING_GUIDES[value] ?? RATING_GUIDES[0];
  return `Click to toggle ${guide.shortLabel} in filter — ${guide.description}`;
}

export function serializeRatingFilter(selected: number[]): string {
  if (selected.length === 0 || selected.length >= 6) return 'all';
  const uniqueSorted = Array.from(new Set(selected)).sort((a, b) => a - b);
  return uniqueSorted.map((r) => (r === 0 ? 'unrated' : String(r))).join(',');
}

export function formatRatingFilterSummary(selected: number[]): string {
  if (selected.length === 0 || selected.length >= 6) return 'all ratings';
  const uniqueSorted = Array.from(new Set(selected)).sort((a, b) => a - b);
  return uniqueSorted.map((r) => RATING_GUIDES[r]?.shortLabel ?? String(r)).join(', ');
}
