import { useEffect, useState } from 'preact/hooks';
import { ApiError, errorMessage, fetchFrameDetail } from './api';
import { FrameImage } from './frame-image';
import { formatUtcTime } from './time';
import type { FrameDetail, FrameSummary } from './types';
import { buildFrameDetailHash } from './url';

interface FrameDetailProps {
  id: number;
  resultFrames: FrameSummary[];
  backHash: string;
  onNavigate: (hash: string) => void;
}

function clamp01(value: number): number {
  if (!Number.isFinite(value)) {
    return 0;
  }
  return Math.min(1, Math.max(0, value));
}

export function FrameDetailView({ id, resultFrames, backHash, onNavigate }: FrameDetailProps) {
  const [detail, setDetail] = useState<FrameDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);
  const [view, setView] = useState<'annotated' | 'raw'>('annotated');
  const [showOverlay, setShowOverlay] = useState(false);
  const [annotatedLoaded, setAnnotatedLoaded] = useState(false);
  const [currentImageLoaded, setCurrentImageLoaded] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setDetail(null);
    setView('annotated');
    setAnnotatedLoaded(false);
    setCurrentImageLoaded(false);
    fetchFrameDetail(id, controller.signal)
      .then((frame) => {
        if (controller.signal.aborted) {
          return;
        }
        setDetail(frame);
        setLoading(false);
      })
      .catch((requestError: unknown) => {
        if (controller.signal.aborted) {
          return;
        }
        if (requestError instanceof ApiError && requestError.status === 404) {
          setError('Frame not found. It may have been pruned from the index.');
        } else {
          setError(errorMessage(requestError));
        }
        setLoading(false);
      });
    return () => controller.abort();
  }, [id, retryNonce]);

  const currentIndex = resultFrames.findIndex((frame) => frame.id === id);
  const previousFrame = currentIndex > 0 ? resultFrames[currentIndex - 1] : null;
  const nextFrame =
    currentIndex >= 0 && currentIndex < resultFrames.length - 1
      ? resultFrames[currentIndex + 1]
      : null;

  if (loading) {
    return (
      <section className="panel">
        <div className="state-card" role="status">
          <h3>Loading frame {id}…</h3>
          <p className="muted">Reading index metadata and detections.</p>
        </div>
      </section>
    );
  }

  if (error || !detail) {
    return (
      <section className="panel">
        <div className="detail-topbar">
          <a href={backHash} className="back-link">
            ← Back to frames
          </a>
        </div>
        <div className="state-card error-card" role="alert">
          <h3>Could not open frame {id}</h3>
          <p>{error ?? 'Frame unavailable.'}</p>
          <button
            type="button"
            className="button-primary"
            onClick={() => setRetryNonce((value) => value + 1)}
          >
            Retry
          </button>
        </div>
      </section>
    );
  }

  const rawAvailable = Boolean(detail.raw_filename) && annotatedLoaded;
  const detections = detail.detections;

  return (
    <section className="panel">
      <div className="detail-topbar">
        <a href={backHash} className="back-link">
          ← Back to frames
        </a>
        <div className="detail-nav" aria-label="Result navigation">
          <button
            type="button"
            className="button-secondary"
            disabled={!previousFrame}
            title="Previous (newer) frame in the current result set"
            onClick={() => previousFrame && onNavigate(buildFrameDetailHash(previousFrame.id))}
          >
            ← Previous
          </button>
          <span className="muted small">
            {currentIndex >= 0
              ? `${currentIndex + 1} of ${resultFrames.length}`
              : 'Not in the loaded result set'}
          </span>
          <button
            type="button"
            className="button-secondary"
            disabled={!nextFrame}
            title="Next (older) frame in the current result set"
            onClick={() => nextFrame && onNavigate(buildFrameDetailHash(nextFrame.id))}
          >
            Next →
          </button>
        </div>
      </div>

      <div className="detail-layout">
        <div className="detail-viewer-column">
          <div className="viewer-toolbar">
            <div className="segmented" role="group" aria-label="Image variant">
              <button
                type="button"
                className={view === 'annotated' ? 'is-active' : ''}
                aria-pressed={view === 'annotated'}
                onClick={() => {
                  setCurrentImageLoaded(false);
                  setView('annotated');
                }}
              >
                Annotated
              </button>
              {rawAvailable ? (
                <button
                  type="button"
                  className={view === 'raw' ? 'is-active' : ''}
                  aria-pressed={view === 'raw'}
                  onClick={() => {
                    setCurrentImageLoaded(false);
                    setView('raw');
                  }}
                >
                  Raw
                </button>
              ) : null}
            </div>
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={showOverlay}
                disabled={detections.length === 0}
                onChange={(event) =>
                  setShowOverlay((event.currentTarget as HTMLInputElement).checked)
                }
              />
              Show detection boxes
            </label>
          </div>
          <div className="frame-viewer">
            <FrameImage
              key={`${detail.id}-${view}`}
              src={view === 'raw' ? `/frames/${detail.id}/raw` : `/frames/${detail.id}/image`}
              alt={
                view === 'raw'
                  ? `Raw saved frame ${detail.id} from ${detail.camera_id}`
                  : `Annotated saved frame ${detail.id} from ${detail.camera_id}`
              }
              onLoaded={() => {
                setCurrentImageLoaded(true);
                if (view === 'annotated') {
                  setAnnotatedLoaded(true);
                }
              }}
              onError={() => setCurrentImageLoaded(false)}
            />
            {showOverlay && currentImageLoaded && detections.length > 0 ? (
              <svg
                className="box-overlay"
                viewBox="0 0 1 1"
                preserveAspectRatio="none"
                role="img"
                aria-label="Detection boxes overlay"
              >
                {detections.map((detection, index) => {
                  const x = clamp01(detection.normalized_box.xmin);
                  const y = clamp01(detection.normalized_box.ymin);
                  const xmax = clamp01(detection.normalized_box.xmax);
                  const ymax = clamp01(detection.normalized_box.ymax);
                  const width = Math.max(0, xmax - x);
                  const height = Math.max(0, ymax - y);
                  return (
                    <rect
                      key={`${detection.label}-${detection.class_id}-${index}`}
                      className="detection-box"
                      x={x}
                      y={y}
                      width={width}
                      height={height}
                    >
                      <title>
                        {detection.label} ({detection.score.toFixed(3)})
                      </title>
                    </rect>
                  );
                })}
              </svg>
            ) : null}
          </div>
          {detections.length > 0 ? (
            <p className="muted small">
              Client-side box overlay uses the stored normalized boxes. It is drawn only in your
              browser.
            </p>
          ) : null}
        </div>

        <div className="detail-info-column">
          <div className="info-card">
            <h2>Frame {detail.id}</h2>
            <p className="muted small">
              {view === 'raw' && detail.raw_filename
                ? 'Showing the unannotated raw sibling.'
                : 'Showing the annotated saved JPEG.'}
            </p>
            <dl className="metadata-grid">
              <div>
                <dt>Camera</dt>
                <dd>{detail.camera_id}</dd>
              </div>
              <div>
                <dt>UTC timestamp</dt>
                <dd>
                  <time dateTime={detail.timestamp} title={detail.timestamp}>
                    {formatUtcTime(detail.timestamp)}
                  </time>
                </dd>
              </div>
              <div>
                <dt>Filename</dt>
                <dd className="mono">{detail.filename}</dd>
              </div>
              <div>
                <dt>Raw sibling</dt>
                <dd className="mono">{detail.raw_filename ?? 'None'}</dd>
              </div>
              <div>
                <dt>Dimensions</dt>
                <dd>
                  {detail.width}×{detail.height}
                </dd>
              </div>
              <div>
                <dt>Detections</dt>
                <dd>{detections.length}</dd>
              </div>
              <div>
                <dt>Timestamp (Unix ns)</dt>
                <dd className="mono">{String(detail.timestamp_unix_ns)}</dd>
              </div>
              <div>
                <dt>Frame ID</dt>
                <dd>{detail.id}</dd>
              </div>
            </dl>
          </div>

          <div className="info-card table-card">
            <h3>Detections</h3>
            {detections.length === 0 ? (
              <p className="muted">No decoded detections were stored for this frame.</p>
            ) : (
              <div className="table-scroll">
                <table className="detections-table">
                  <thead>
                    <tr>
                      <th>Label</th>
                      <th>Class ID</th>
                      <th>Score</th>
                      <th>Pixel box (x, y, w, h)</th>
                      <th>Normalized box (xmin, ymin, xmax, ymax)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {detections.map((detection, index) => (
                      <tr key={`${detection.label}-${detection.class_id}-${index}`}>
                        <td>{detection.label}</td>
                        <td>{detection.class_id}</td>
                        <td>{detection.score.toFixed(3)}</td>
                        <td className="mono">
                          {detection.box.x}, {detection.box.y}, {detection.box.width},{' '}
                          {detection.box.height}
                        </td>
                        <td className="mono">
                          {detection.normalized_box.xmin.toFixed(4)},{' '}
                          {detection.normalized_box.ymin.toFixed(4)},{' '}
                          {detection.normalized_box.xmax.toFixed(4)},{' '}
                          {detection.normalized_box.ymax.toFixed(4)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
