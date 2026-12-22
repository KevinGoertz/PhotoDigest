import { useEffect, useState } from 'react';
import { api, isTauriRuntime } from '../api';

interface PhotoImageProps {
  folder?: string;
  fileName?: string;
  variant?: 'small' | 'view' | 'original';
  cacheKey?: number;
  recycleId?: string;
  alt: string;
  className?: string;
  loading?: 'lazy' | 'eager';
}

export function PhotoImage({
  folder = '',
  fileName = '',
  variant = 'small',
  cacheKey,
  recycleId,
  alt,
  className,
  loading = 'lazy',
}: PhotoImageProps) {
  const syncSrc = !isTauriRuntime()
    ? recycleId
      ? api.getRecycleBinImageUrl(recycleId)
      : api.getImageUrl(folder, fileName, variant, cacheKey)
    : null;

  const [asyncSrc, setAsyncSrc] = useState<string | null>(null);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let cancelled = false;
    setAsyncSrc(null);
    const load = recycleId
      ? api.resolveRecycleBinSrc(recycleId)
      : api.resolveImageSrc(folder, fileName, variant, cacheKey);

    load
      .then((src) => {
        if (!cancelled) setAsyncSrc(src);
      })
      .catch(() => {
        if (!cancelled) setAsyncSrc(null);
      });

    return () => {
      cancelled = true;
    };
  }, [folder, fileName, variant, cacheKey, recycleId]);

  const src = syncSrc ?? asyncSrc;

  if (!src) {
    return (
      <div
        className={`${className ?? ''} bg-[var(--bg-subtle)] animate-pulse`}
        aria-label={`Loading ${alt}`}
      />
    );
  }

  return (
    <img
      src={src}
      alt={alt}
      loading={loading}
      referrerPolicy="no-referrer"
      className={className}
    />
  );
}
