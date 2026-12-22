import { ImageOff } from 'lucide-react';
import { useEffect, useState } from 'react';
import { api } from '../api';
import { CachedImageRecord } from '../types';

interface PhotoImageProps {
  folder?: string;
  fileName?: string;
  variant?: 'small' | 'view' | 'original';
  cacheKey?: number;
  fileSize?: number;
  modifiedAt?: number;
  recycleId?: string;
  alt: string;
  className?: string;
  loading?: 'lazy' | 'eager';
  onMetaLoaded?: (meta: CachedImageRecord) => void;
}

export function PhotoImage({
  folder = '',
  fileName = '',
  variant = 'small',
  cacheKey,
  fileSize,
  modifiedAt,
  recycleId,
  alt,
  className,
  loading = 'lazy',
}: PhotoImageProps) {
  const src = recycleId
    ? api.getBinaryRecycleBinUrl(recycleId)
    : api.getBinaryImageUrl(folder, fileName, variant, cacheKey, fileSize, modifiedAt);

  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setError(null);
  }, [src]);

  if (error) {
    return (
      <div
        className={`${className ?? ''} bg-[var(--bg-subtle)] flex flex-col items-center justify-center gap-1.5 p-3 text-center text-[var(--text-muted)]`}
        title={error}
        role="img"
        aria-label={`Failed to load ${alt}: ${error}`}
      >
        <ImageOff className="w-5 h-5 shrink-0 opacity-70" />
        <span className="text-[11px] leading-tight line-clamp-2 max-w-full">
          {variant === 'view' ? error : 'Preview failed'}
        </span>
      </div>
    );
  }

  return (
    <img
      src={src}
      alt={alt}
      loading={loading}
      decoding="async"
      referrerPolicy="no-referrer"
      onLoad={() => api.markImageUrlLoaded(src)}
      onError={() => setError('Unable to load image')}
      className={className}
    />
  );
}
