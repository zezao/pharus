import { useState } from 'preact/hooks';

interface FrameImageProps {
  src: string;
  alt: string;
  className?: string;
  onLoaded?: () => void;
  onError?: () => void;
}

type ImageStatus = 'loading' | 'loaded' | 'error';

export function FrameImage({ src, alt, className, onLoaded, onError }: FrameImageProps) {
  const [imageState, setImageState] = useState<{ src: string; status: ImageStatus }>({
    src,
    status: 'loading',
  });
  const status: ImageStatus = imageState.src === src ? imageState.status : 'loading';

  if (status === 'error') {
    return (
      <div className={`image-fallback ${className ?? ''}`} role="status">
        <strong>Image unavailable</strong>
        <span>
          Image serving may be disabled (api.serve_images = false), or the saved file was pruned or
          is not available.
        </span>
      </div>
    );
  }

  return (
    <img
      src={src}
      alt={alt}
      className={`frame-image ${status === 'loading' ? 'is-loading' : ''} ${className ?? ''}`}
      loading="lazy"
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
