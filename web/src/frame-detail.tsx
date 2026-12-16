import { useEffect, useState } from 'preact/hooks';
import { ApiError, errorMessage, fetchFrameDetail, fetchFrameNeighbors } from './api';
import { FrameImage } from './frame-image';
import { formatUtcTimestampFull } from './time';
import type { Detection, FrameDetail, FrameNeighbors, FrameSummary } from './types';
import { buildFrameDetailHash, EMPTY_FILTERS, type FramesRouteState } from './url';

interface FrameDetailProps {
  id: number;
  resultFrames: FrameSummary[];
  backHash: string;
  onNavigate: (hash: string) => void;
  context?: FramesRouteState;
}

type DetectionTone = 'person' | 'car' | 'dog' | 'other';

function clamp01(value: number): number {
  if (!Number.isFinite(value)) {
    return 0;
  }
  return Math.min(1, Math.max(0, value));
}

export function detectionTone(label: string): DetectionTone {
  switch (label.trim().toLowerCase()) {
    case 'person':
      return 'person';
    case 'car':
      return 'car';
    case 'dog':
      return 'dog';
    default:
      return 'other';
  }
}

function ChevronLeft() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="m15 18-6-6 6-6" />
    </svg>
  );
}

function ChevronRight() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="m9 18 6-6-6-6" />
    </svg>
  );
}

export function DetectionOverlay({
  width,
  height,
  detections,
  label,
}: {
  width: number;
  height: number;
  detections: Detection[];
  label: string;
}) {
  const safeWidth = Number.isFinite(width) && width > 0 ? width : 1;
  const safeHeight = Number.isFinite(height) && height > 0 ? height : 1;
  return (
    <svg
      className="box-overlay boxes-overlay"
      viewBox={`0 0 ${safeWidth} ${safeHeight}`}
      preserveAspectRatio="xMidYMid meet"
      role="img"
      aria-label={label}
    >
      {detections.map((detection, index) => {
        const xmin = clamp01(detection.normalized_box.xmin);
        const ymin = clamp01(detection.normalized_box.ymin);
        const xmax = clamp01(detection.normalized_box.xmax);
        const ymax = clamp01(detection.normalized_box.ymax);
        const x = xmin * safeWidth;
        const y = ymin * safeHeight;
        const boxWidth = Math.max(0, xmax - xmin) * safeWidth;
        const boxHeight = Math.max(0, ymax - ymin) * safeHeight;
        const chip = `${detection.label} ${detection.score.toFixed(2)}`;
        const chipWidth = Math.max(46, chip.length * 6 + 10);
        const chipHeight = 16;
        const tone = detectionTone(detection.label);
        return (
          <g
            key={`${detection.label}-${detection.class_id}-${index}`}
            className={`det-group det-${tone}`}
          >
            <rect
              className="detection-box"
              x={x}
              y={y}
              width={boxWidth}
              height={boxHeight}
            >
              <title>
                {detection.label} ({detection.score.toFixed(3)})
              </title>
            </rect>
            <rect
              className="detection-chip-bg"
              x={x}
              y={y}
              width={chipWidth}
              height={chipHeight}
            />
            <text className="detection-chip-text" x={x + 5} y={y + 11}>
              {chip}
            </text>
          </g>
        );
      })}
    </svg>
  );
}

export function FrameDetailView({
  id,
  resultFrames,
  backHash,
  onNavigate,
  context,
}: FrameDetailProps) {
  const [detail, setDetail] = useState<FrameDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);
  const [view, setView] = useState<'annotated' | 'raw'>('annotated');
  const [showOverlay, setShowOverlay] = useState(false);
  const [currentImageLoaded, setCurrentImageLoaded] = useState(false);
  const [neighbors, setNeighbors] = useState<FrameNeighbors | null>(null);
  const [contextLoading, setContextLoading] = useState(false);
  const [contextError, setContextError] = useState<string | null>(null);
  const [contextRetryNonce, setContextRetryNonce] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setDetail(null);
    setView('annotated');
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
  const inMemory = currentIndex >= 0;
  const contextFilters = context?.filters ?? EMPTY_FILTERS;

  useEffect(() => {
    if (inMemory) {
      setNeighbors(null);
      setContextLoading(false);
      setContextError(null);
      return;
    }
    const controller = new AbortController();
    setNeighbors(null);
    setContextLoading(true);
    setContextError(null);
    fetchFrameNeighbors(id, contextFilters, controller.signal)
      .then((response) => {
        if (controller.signal.aborted) {
          return;
        }
        setNeighbors(response);
        setContextLoading(false);
      })
      .catch((requestError: unknown) => {
        if (controller.signal.aborted) {
          return;
        }
        setContextError(errorMessage(requestError));
        setContextLoading(false);
      });
    return () => controller.abort();
  }, [
    id,
    inMemory,
    contextFilters.camera,
    contextFilters.label,
    contextFilters.fromUnixNs,
    contextFilters.toUnixNs,
    contextFilters.sort,
    contextRetryNonce,
  ]);

  let previousFrame: FrameSummary | null = null;
  let nextFrame: FrameSummary | null = null;
  let positionLabel = 'Not in the loaded result set';
  if (inMemory) {
    previousFrame = currentIndex > 0 ? resultFrames[currentIndex - 1] : null;
    nextFrame =
      currentIndex < resultFrames.length - 1 ? resultFrames[currentIndex + 1] : null;
    positionLabel = `${currentIndex + 1} of ${resultFrames.length}`;
  } else if (neighbors) {
    if (neighbors.in_result) {
      previousFrame = neighbors.previous;
      nextFrame = neighbors.next;
      positionLabel =
        neighbors.position !== null
          ? `${neighbors.position} of ${neighbors.total}`
          : `${neighbors.total} matching frames`;
    } else {
      positionLabel = `Not in the filtered result set (${neighbors.total} matching)`;
    }
  } else if (contextLoading) {
    positionLabel = 'Loading result-set context…';
  } else if (contextError) {
    positionLabel = 'Result-set context unavailable';
  }
  const previousId = previousFrame?.id;
  const nextId = nextFrame?.id;
  const previousHash = previousId !== undefined ? buildFrameDetailHash(previousId, context) : null;
  const nextHash = nextId !== undefined ? buildFrameDetailHash(nextId, context) : null;

  useEffect(() => {
    if (!detail) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (
        event.defaultPrevented ||
        event.metaKey ||
        event.ctrlKey ||
        event.altKey
      ) {
        return;
      }
      const target = event.target as HTMLElement | null;
      if (target) {
        const tagName = target.tagName;
        if (
          tagName === 'INPUT' ||
          tagName === 'TEXTAREA' ||
          tagName === 'SELECT' ||
          target.isContentEditable
        ) {
          return;
        }
      }
      if (event.key === '[' && previousHash) {
        event.preventDefault();
        onNavigate(previousHash);
      } else if (event.key === ']' && nextHash) {
        event.preventDefault();
        onNavigate(nextHash);
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [detail, previousHash, nextHash, onNavigate]);

  if (loading) {
    return (
      <main className="container main-wrap">
        <div className="state-card" role="status">
          <h3>Loading frame {id}…</h3>
          <p className="muted">Reading index metadata and detections.</p>
        </div>
      </main>
    );
  }

  if (error || !detail) {
    return (
      <main className="container main-wrap">
        <div className="detail-error-bar">
          <a href={backHash} className="back-link">
            <ChevronLeft />
            <span>Frames</span>
          </a>
        </div>
        <div className="state-card error-card" role="alert">
          <h3>Could not open frame {id}</h3>
          <p>{error ?? 'Frame unavailable.'}</p>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setRetryNonce((value) => value + 1)}
          >
            Retry
          </button>
        </div>
      </main>
    );
  }

  const rawAvailable = Boolean(detail.raw_filename);
  const detections = detail.detections;
  const detectionCountLabel = `${detections.length} ${
    detections.length === 1 ? 'detection' : 'detections'
  }`;

  return (
    <main className="split-main">
      <section aria-label="Frame viewport" className="viewport-col">
        <div className="control-strip">
          <div className="breadcrumb-group">
            <a
              href={backHash}
              className="back-link"
              title="Back to Frames (preserves loaded result set)"
            >
              <ChevronLeft />
              <span>Frames</span>
            </a>
            <span className="breadcrumb-sep" aria-hidden="true">
              /
            </span>
            <h1 className="filename-heading">{detail.filename}</h1>
          </div>
          <div className="controls-right">
            <div className="seg-group" role="group" aria-label="Image source">
              <button
                type="button"
                className="seg-btn"
                aria-pressed={view === 'annotated'}
                onClick={() => {
                  setCurrentImageLoaded(false);
                  setView('annotated');
                }}
              >
                Annotated
              </button>
              <button
                type="button"
                className="seg-btn"
                aria-pressed={view === 'raw'}
                disabled={!rawAvailable}
                title={!rawAvailable ? 'No raw image for this frame' : undefined}
                onClick={() => {
                  if (!rawAvailable) {
                    return;
                  }
                  setCurrentImageLoaded(false);
                  setView('raw');
                }}
              >
                Raw
              </button>
            </div>
            {!rawAvailable ? <span className="no-raw-note">No raw image for this frame</span> : null}
            <label
              className="checkbox-label"
              title={
                view === 'annotated'
                  ? 'Detection boxes are already drawn on annotated images; switch to Raw to show the client-side overlay'
                  : undefined
              }
            >
              <input
                type="checkbox"
                aria-label="Show detection boxes"
                checked={showOverlay}
                disabled={view !== 'raw' || detections.length === 0}
                onChange={(event) =>
                  setShowOverlay((event.currentTarget as HTMLInputElement).checked)
                }
              />
              <span>Show detection boxes</span>
              <span className="client-hint">Raw view only</span>
            </label>
          </div>
        </div>

        {!inMemory && contextError ? (
          <div className="error-banner" role="alert">
            <p>Result-set context unavailable: {contextError}</p>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => setContextRetryNonce((value) => value + 1)}
            >
              Retry context
            </button>
          </div>
        ) : null}

        <div className="viewport-stage">
          <div className="image-frame">
            <FrameImage
              key={`${detail.id}-${view}`}
              src={view === 'raw' ? `/frames/${detail.id}/raw` : `/frames/${detail.id}/image`}
              alt={
                view === 'raw'
                  ? `Raw saved frame ${detail.id} from ${detail.camera_id}`
                  : `Annotated saved frame ${detail.id} from ${detail.camera_id}`
              }
              variant="detail"
              onLoaded={() => setCurrentImageLoaded(true)}
              onError={() => setCurrentImageLoaded(false)}
            />
            {showOverlay && view === 'raw' && currentImageLoaded && detections.length > 0 ? (
              <DetectionOverlay
                width={detail.width}
                height={detail.height}
                detections={detections}
                label="Detection boxes overlay"
              />
            ) : null}
          </div>
        </div>

        <footer className="viewport-footer">
          <button
            type="button"
            className="btn"
            disabled={!previousFrame}
            title="Previous frame in the current result set"
            onClick={() => previousHash && onNavigate(previousHash)}
          >
            <ChevronLeft />
            <span>Previous frame</span>
            <kbd>[</kbd>
          </button>
          <span className="pos-indicator">{positionLabel}</span>
          <button
            type="button"
            className="btn"
            disabled={!nextFrame}
            title="Next frame in the current result set"
            onClick={() => nextHash && onNavigate(nextHash)}
          >
            <kbd>]</kbd>
            <span>Next frame</span>
            <ChevronRight />
          </button>
        </footer>
      </section>

      <aside aria-label="Frame inspector" className="inspector-col">
        <div className="inspector-head">
          <h2>Frame metadata</h2>
          <span className="count-badge">{detectionCountLabel}</span>
        </div>
        <dl className="kv-list">
          <div className="kv-row">
            <dt>Frame ID</dt>
            <dd>{detail.id}</dd>
          </div>
          <div className="kv-row">
            <dt>Camera</dt>
            <dd>{detail.camera_id}</dd>
          </div>
          <div className="kv-row">
            <dt>Dimensions</dt>
            <dd>
              {detail.width} × {detail.height}
            </dd>
          </div>
          <div className="kv-row">
            <dt>Filename</dt>
            <dd>{detail.filename}</dd>
          </div>
          <div className="kv-row">
            <dt>Raw filename</dt>
            <dd>{detail.raw_filename ?? 'none'}</dd>
          </div>
          <div className="kv-row">
            <dt>Timestamp (UTC)</dt>
            <dd>
              <time dateTime={detail.timestamp} title={detail.timestamp}>
                {formatUtcTimestampFull(detail.timestamp)}
              </time>
            </dd>
          </div>
          <div className="kv-row kv-row-secondary">
            <dt>Timestamp (Unix ns)</dt>
            <dd>{String(detail.timestamp_unix_ns)}</dd>
          </div>
          <div className="kv-row">
            <dt>Detection count</dt>
            <dd>{detections.length}</dd>
          </div>
        </dl>

        <div className="inspector-head">
          <h2>Detections</h2>
          <span className="inspector-hint">Class · Score · Bounds</span>
        </div>
        {detections.length === 0 ? (
          <div className="empty-detections">
            No decoded detections were stored for this frame.
          </div>
        ) : (
          <div className="det-table-wrap">
            <table className="det-table">
              <thead>
                <tr>
                  <th scope="col">Label</th>
                  <th scope="col">Score</th>
                  <th scope="col">Pixel / Norm Box</th>
                </tr>
              </thead>
              <tbody>
                {detections.map((detection, index) => (
                  <tr key={`${detection.label}-${detection.class_id}-${index}`}>
                    <td>
                      <span className="label-cell">
                        <span
                          className={`class-dot det-${detectionTone(detection.label)}`}
                          aria-hidden="true"
                        />
                        <span>{detection.label}</span>
                        <span className="class-id" title="Model class ID">
                          class {detection.class_id}
                        </span>
                      </span>
                    </td>
                    <td>{detection.score.toFixed(3)}</td>
                    <td>
                      <div className="box-lines">
                        <span>
                          [{detection.box.x}, {detection.box.y}, {detection.box.width},{' '}
                          {detection.box.height}]
                        </span>
                        <span className="box-norm">
                          [{detection.normalized_box.xmin.toFixed(3)},{' '}
                          {detection.normalized_box.ymin.toFixed(3)},{' '}
                          {detection.normalized_box.xmax.toFixed(3)},{' '}
                          {detection.normalized_box.ymax.toFixed(3)}]
                        </span>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </aside>
    </main>
  );
}
