import { useState } from 'preact/hooks';

interface FrameImageProps {
  src: string;
  alt: string;
  className?: string;
  variant?: 'card' | 'detail' | 'latest';
  onLoaded?: () => void;
  onError?: () => void;
}

type ImageStatus = 'loading' | 'loaded' | 'error';

function ImageOffIcon() {
  return (
    <svg
      width="20"
      height="20"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="m2 2 20 20" />
      <path d="M10.41 10.41a2 2 0 1 1-2.83-2.83" />
      <line x1="13.5" y1="13.5" x2="6" y2="21" />
      <line x1="18" y1="12" x2="21" y2="15" />
      <path d="M3.59 3.59A1.99 1.99 0 0 0 3 5v14a2 2 0 0 0 2 2h14c.55 0 1.05-.22 1.41-.59" />
      <path d="M21 15V5a2 2 0 0 0-2-2H9" />
    </svg>
  );
}

function AlertIcon() {
  return (
    <svg
      width="24"
      height="24"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="m2 2 20 20" />
      <path d="M10.41 10.41a2 2 0 1 1-2.83-2.83" />
      <line x1="13.5" y1="13.5" x2="6" y2="21" />
      <line x1="18" y1="12" x2="21" y2="15" />
      <path d="M3.59 3.59A1.99 1.99 0 0 0 3 5v14a2 2 0 0 0 2 2h14c.55 0 1.05-.22 1.41-.59" />
      <path d="M21 15V5a2 2 0 0 0-2-2H9" />
    </svg>
  );
}

export function FrameImage({ src, alt, className, variant = 'card', onLoaded, onError }: FrameImageProps) {
  const [imageState, setImageState] = useState<{ src: string; status: ImageStatus }>({
    src,
    status: 'loading',
  });
  const status: ImageStatus = imageState.src === src ? imageState.status : 'loading';

  if (status === 'error') {
    if (variant === 'detail' || variant === 'latest') {
      return (
        <div
          className={`unavailable-box image-fallback image-fallback-${variant} ${className ?? ''}`}
          role="status"
        >
          <AlertIcon />
          <h2>Image unavailable</h2>
          <p>
            Image serving may be disabled (<span className="mono">api.serve_images = false</span>) or
            the JPEG may be missing or pruned.{' '}
            {variant === 'detail'
              ? 'SQLite metadata and detection boxes remain intact.'
              : 'Snapshot metadata remains available.'}
          </p>
        </div>
      );
    }
    return (
      <div className={`frame-placeholder image-fallback ${className ?? ''}`} role="status">
        <ImageOffIcon />
        <span className="frame-placeholder-title">No image available</span>
        <span className="frame-placeholder-sub">
          Image serving may be disabled (<span className="mono">api.serve_images = false</span>) or
          the file may be missing or pruned.
        </span>
      </div>
    );
  }

  return (
    <img
      src={src}
      alt={alt}
      className={`frame-image ${status === 'loading' ? 'is-loading' : ''} ${className ?? ''}`}
      loading={variant === 'card' ? 'lazy' : 'eager'}
      onLoad={() => {
        setImageState({ src, status: 'loaded' });
        onLoaded?.();
      }}
      onError={() => {
        setImageState({ src, status: 'error' });
        onError?.();
      }}
    />
  );
}
