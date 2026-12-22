import { ImageOff } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api, isImageLoadCancelled, isTauriRuntime } from '../api';
import { CachedImageRecord } from '../types';

interface PhotoImageProps {
  folder?: string;
  fileName?: string;
  variant?: 'small' | 'view' | 'original';
  cacheKey?: number;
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
  recycleId,
  alt,
  className,
  loading = 'lazy',
  onMetaLoaded,
}: PhotoImageProps) {
  const isTauri = isTauriRuntime();
  const syncSrc = !isTauri
    ? recycleId
      ? api.getRecycleBinImageUrl(recycleId)
      : api.getImageUrl(folder, fileName, variant, cacheKey)
    : null;

  const placeholderRef = useRef<HTMLDivElement | null>(null);
  const onMetaLoadedRef = useRef(onMetaLoaded);
  onMetaLoadedRef.current = onMetaLoaded;

  const [inView, setInView] = useState(!isTauri || loading === 'eager');
  const [asyncSrc, setAsyncSrc] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!isTauri || loading === 'eager') {
      setInView(true);
      return;
    }
    const el = placeholderRef.current;
    if (!el) return;
    if (typeof IntersectionObserver === 'undefined') {
      setInView(true);
      return;
    }

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setInView(true);
          observer.disconnect();
        }
      },
      { rootMargin: '300px' }
    );
    observer.observe(el);
    return () => observer.disconnect();
  }, [isTauri, loading, folder, fileName, recycleId]);

  useEffect(() => {
    if (!isTauri || !inView) return;
    let cancelled = false;
    setAsyncSrc(null);
    setError(null);

    if (recycleId) {
      api
        .resolveRecycleBinSrc(recycleId)
        .then((src) => {
          if (!cancelled) setAsyncSrc(src);
        })
        .catch((err) => {
          if (cancelled || isImageLoadCancelled(err)) return;
          setError(err instanceof Error ? err.message : 'Unable to load preview');
        });
    } else {
      api
        .resolveImageWithMeta(
          folder,
          fileName,
          variant,
          cacheKey,
          loading === 'eager' ? 'active' : 'grid'
        )
        .then((res) => {
          if (cancelled) return;
          setAsyncSrc(res.src);
          if (res.meta && onMetaLoadedRef.current) {
            onMetaLoadedRef.current(res.meta);
          }
        })
        .catch((err) => {
          if (cancelled || isImageLoadCancelled(err)) return;
          setError(err instanceof Error ? err.message : 'Unable to load image');
        });
    }

    return () => {
      cancelled = true;
    };
  }, [isTauri, inView, folder, fileName, variant, cacheKey, recycleId]);

  const src = syncSrc ?? asyncSrc;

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

  if (!src) {
    return (
      <div
        ref={placeholderRef}
        className={`${className ?? ''} bg-[var(--bg-subtle)] ${inView ? 'animate-pulse' : ''}`}
        aria-label={inView ? `Loading ${alt}` : alt}
      />
    );
  }

  return (
    <img
      src={src}
      alt={alt}
      loading={loading}
      referrerPolicy="no-referrer"
      onError={() => setError('Unable to load image')}
      className={className}
    />
  );
}
