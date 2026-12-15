import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { errorMessage, fetchFrameDetail, fetchLatestFrame } from './api';
import { DetectionOverlay, detectionTone } from './frame-detail';
import { FrameImage } from './frame-image';
import { formatUtcTime, formatUtcTimestampFull } from './time';
import type { CameraSummary, FrameDetail, FrameSummary } from './types';
import {
  buildFrameDetailHash,
  buildLatestHash,
  EMPTY_FILTERS,
  type LatestRouteState,
} from './url';

interface LatestViewProps {
  state: LatestRouteState;
  cameras: CameraSummary[];
  labels: string[];
  onNavigate: (hash: string) => void;
  onResultFrames: (frames: FrameSummary[]) => void;
}

function withCurrentOption(options: string[], current: string): string[] {
  if (!current || options.includes(current)) {
    return options;
  }
  return [current, ...options];
}

function RefreshIcon() {
  return (
    <svg
      width="13"
      height="13"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M21 12a9 9 0 1 1-2.64-6.36" />
      <polyline points="21 3 21 9 15 9" />
    </svg>
  );
}

function ArrowRightIcon() {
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
      <path d="M5 12h14" />
      <path d="m12 5 7 7-7 7" />
    </svg>
  );
}

function AlertCircleIcon() {
  return (
    <svg
      width="15"
      height="15"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="12" cy="12" r="10" />
      <line x1="12" y1="8" x2="12" y2="12" />
      <line x1="12" y1="16" x2="12.01" y2="16" />
    </svg>
  );
}

function EmptyFrameIcon() {
  return (
    <svg
      width="24"
      height="24"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="empty-state-icon"
      aria-hidden="true"
    >
      <rect x="3" y="3" width="18" height="18" rx="2" />
      <path d="M3 9h18" />
    </svg>
  );
}

const REFRESH_INTERVALS = [2, 5, 10] as const;

export function LatestView({
  state,
  cameras,
  labels,
  onNavigate,
  onResultFrames,
}: LatestViewProps) {
  const { filters } = state;
  const [intervalSeconds, setIntervalSeconds] = useState<number>(0);
  const [frame, setFrame] = useState<FrameSummary | null>(null);
  const [detail, setDetail] = useState<FrameDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailRetryNonce, setDetailRetryNonce] = useState(0);
  const [imageFailed, setImageFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [initialLoading, setInitialLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [lastUpdated, setLastUpdated] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);
  const [hidden, setHidden] = useState<boolean>(() =>
    typeof document !== 'undefined' ? document.hidden : false,
  );
  const busyRef = useRef(false);
  const requestIdRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const load = useCallback(
    async (reset: boolean) => {
      if (busyRef.current) {
        return;
      }
      busyRef.current = true;
      setBusy(true);
      const controller = new AbortController();
      abortRef.current?.abort();
      abortRef.current = controller;
      const requestId = ++requestIdRef.current;
      if (reset) {
        setFrame(null);
        setDetail(null);
        setDetailError(null);
        setDetailLoading(false);
        onResultFrames([]);
        setError(null);
        setLastUpdated(null);
        setInitialLoading(true);
      }
      try {
        const page = await fetchLatestFrame(
          { camera: filters.camera, label: filters.label },
          controller.signal,
        );
        if (requestId !== requestIdRef.current || controller.signal.aborted) {
          return;
        }
        const nextFrame = page.frames[0] ?? null;
        setFrame(nextFrame);
        onResultFrames(nextFrame ? [nextFrame] : []);
        setError(null);
        setLastUpdated(new Date().toISOString());
        setInitialLoading(false);
      } catch (requestError: unknown) {
        if (requestId !== requestIdRef.current || controller.signal.aborted) {
          return;
        }
        setError(errorMessage(requestError));
        setInitialLoading(false);
      } finally {
        if (requestId === requestIdRef.current) {
          busyRef.current = false;
          setBusy(false);
          if (abortRef.current === controller) {
            abortRef.current = null;
          }
        }
      }
    },
    [filters.camera, filters.label, onResultFrames],
  );

  useEffect(() => {
    requestIdRef.current += 1;
    abortRef.current?.abort();
    abortRef.current = null;
    busyRef.current = false;
    setBusy(false);
    setFrame(null);
    setDetail(null);
    setDetailError(null);
    setDetailLoading(false);
    onResultFrames([]);
    setError(null);
    setLastUpdated(null);
    setInitialLoading(true);
    void load(true);
    return () => {
      requestIdRef.current += 1;
      abortRef.current?.abort();
      abortRef.current = null;
      busyRef.current = false;
    };
  }, [filters.camera, filters.label, retryNonce, load, onResultFrames]);

  const frameId = frame?.id;

  useEffect(() => {
    if (frameId === undefined) {
      setDetail(null);
      setDetailError(null);
      setDetailLoading(false);
      return;
    }
    const controller = new AbortController();
    setDetail(null);
    setDetailError(null);
    setDetailLoading(true);
    fetchFrameDetail(frameId, controller.signal)
      .then((response) => {
        if (controller.signal.aborted) {
          return;
        }
        setDetail(response);
        setDetailLoading(false);
      })
      .catch((requestError: unknown) => {
        if (controller.signal.aborted) {
          return;
        }
        setDetailError(errorMessage(requestError));
        setDetailLoading(false);
      });
    return () => controller.abort();
  }, [frameId, detailRetryNonce]);

  useEffect(() => {
    setImageFailed(false);
  }, [frameId]);

  useEffect(() => {
    const handleVisibility = () => setHidden(document.hidden);
    document.addEventListener('visibilitychange', handleVisibility);
    return () => document.removeEventListener('visibilitychange', handleVisibility);
  }, []);

  useEffect(() => {
    if (hidden || intervalSeconds === 0) {
      return;
    }
    const timer = window.setInterval(() => {
      if (document.hidden) {
        return;
      }
      void load(false);
    }, intervalSeconds * 1000);
    return () => window.clearInterval(timer);
  }, [hidden, intervalSeconds, load]);

  const cameraOptions = withCurrentOption(
    cameras.map((camera) => camera.camera_id),
    filters.camera,
  );
  const labelOptions = withCurrentOption(labels, filters.label);

  const activeDetail = detail && frame && detail.id === frame.id ? detail : null;
  const detections = activeDetail?.detections ?? [];
  const detectionCountLabel = frame
    ? `${frame.detection_count} ${frame.detection_count === 1 ? 'detection' : 'detections'}`
    : '';
  const pollingStatus =
    intervalSeconds === 0
      ? 'Polling /frames?limit=1 · Off (manual refresh)'
      : hidden
        ? 'Polling /frames?limit=1 · Auto-refresh paused while the tab is hidden'
        : `Polling /frames?limit=1 · Auto-refresh every ${intervalSeconds}s`;
  const updatedText = lastUpdated ? ` · Last updated ${formatUtcTime(lastUpdated)}` : '';
  const hiddenTabNote =
    intervalSeconds === 0
      ? 'Auto-refresh is off'
      : hidden
        ? 'Paused while tab is hidden'
        : `Auto-refresh active (${intervalSeconds}s) · Pauses automatically when tab is hidden`;

  return (
    <main className="split-main">
      <section aria-label="Latest saved frame viewport" className="viewport-col">
        <div className="control-strip">
          <div className="heading-block">
            <div className="heading-top">
              <h1>Latest saved frame</h1>
              <span className="not-live-copy">Newest saved detection frame — not live video.</span>
            </div>
            <span className="polling-line" role="status">
              {pollingStatus}
              {updatedText}
            </span>
          </div>

          <div className="polling-controls">
            <div className="field-group">
              <label htmlFor="latest-camera" className="field-label">
                Camera
              </label>
              <select
                id="latest-camera"
                className="field-select"
                value={filters.camera}
                onChange={(event) => {
                  const camera = (event.currentTarget as HTMLSelectElement).value;
                  onNavigate(buildLatestHash({ camera, label: filters.label }));
                }}
              >
                <option value="">All cameras</option>
                {cameraOptions.map((camera) => (
                  <option key={camera} value={camera}>
                    {camera}
                  </option>
                ))}
              </select>
            </div>

            <div className="field-group">
              <label htmlFor="latest-label" className="field-label">
                Label
              </label>
              <select
                id="latest-label"
                className="field-select"
                value={filters.label}
                onChange={(event) => {
                  const label = (event.currentTarget as HTMLSelectElement).value;
                  onNavigate(buildLatestHash({ camera: filters.camera, label }));
                }}
              >
                <option value="">All labels</option>
                {labelOptions.map((label) => (
                  <option key={label} value={label}>
                    {label}
                  </option>
                ))}
              </select>
            </div>

            <div className="seg-group" role="group" aria-label="Auto-refresh interval">
              <button
                type="button"
                className="seg-btn"
                aria-pressed={intervalSeconds === 0}
                onClick={() => setIntervalSeconds(0)}
              >
                Off
              </button>
              {REFRESH_INTERVALS.map((seconds) => (
                <button
                  key={seconds}
                  type="button"
                  className="seg-btn"
                  aria-pressed={intervalSeconds === seconds}
                  onClick={() => setIntervalSeconds(seconds)}
                >
                  {seconds}s
                </button>
              ))}
            </div>

            <button
              type="button"
              className="btn btn-primary"
              disabled={busy}
              onClick={() => void load(false)}
            >
              <RefreshIcon />
              <span>{busy ? 'Refreshing…' : 'Refresh now'}</span>
            </button>
          </div>
        </div>

        <div className="viewport-stage">
          <div className="status-bar-row">
            <span className="hidden-tab-note">{hiddenTabNote}</span>
          </div>

          {error && frame ? (
            <div className="error-banner" role="alert">
              <span className="error-banner-icon">
                <AlertCircleIcon />
              </span>
              <span className="error-banner-text">
                Refresh failed — showing last good frame. {error}
              </span>
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => void load(false)}
              >
                Retry
              </button>
            </div>
          ) : null}

          {initialLoading && !frame ? (
            <div className="placeholder-box" role="status">
              <RefreshIcon />
              <h2>Loading latest saved frame…</h2>
              <p>Not a live stream; this is the newest indexed snapshot.</p>
            </div>
          ) : !frame && error ? (
            <div className="placeholder-box" role="alert">
              <AlertCircleIcon />
              <h2>Could not load the latest frame</h2>
              <p>{error}</p>
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => setRetryNonce((value) => value + 1)}
              >
                Retry
              </button>
            </div>
          ) : !frame ? (
            <div className="placeholder-box">
              <EmptyFrameIcon />
              <h2>No saved frames match these filters</h2>
              <p>Adjust camera or label filters, or wait for the daemon to index a new detection frame.</p>
            </div>
          ) : (
            <div className="image-frame">
              <FrameImage
                key={frame.id}
                src={`/frames/${frame.id}/image`}
                alt={`Newest saved frame ${frame.id} from ${frame.camera_id}`}
                variant="latest"
                onLoaded={() => setImageFailed(false)}
                onError={() => setImageFailed(true)}
              />
              {!imageFailed ? <span className="cam-badge">{frame.camera_id}</span> : null}
              {!imageFailed && activeDetail && detections.length > 0 ? (
                <DetectionOverlay
                  width={activeDetail.width}
                  height={activeDetail.height}
                  detections={detections}
                  label="Detection boxes overlay"
                />
              ) : null}
            </div>
          )}
        </div>
      </section>

      <aside aria-label="Snapshot inspector" className="inspector-col latest-inspector">
        {frame ? (
          <>
            <div>
              <div className="inspector-head">
                <h2>Snapshot metadata</h2>
                <span className="count-badge">{detectionCountLabel}</span>
              </div>
              <dl className="kv-list">
                <div className="kv-row">
                  <dt>Frame ID</dt>
                  <dd>{frame.id}</dd>
                </div>
                <div className="kv-row">
                  <dt>Camera</dt>
                  <dd>{frame.camera_id}</dd>
                </div>
                <div className="kv-row">
                  <dt>Dimensions</dt>
                  <dd>
                    {frame.width} × {frame.height}
                  </dd>
                </div>
                <div className="kv-row">
                  <dt>Filename</dt>
                  <dd>{frame.filename}</dd>
                </div>
                <div className="kv-row">
                  <dt>Timestamp (UTC)</dt>
                  <dd>
                    <time dateTime={frame.timestamp} title={frame.timestamp}>
                      {formatUtcTimestampFull(frame.timestamp)}
                    </time>
                  </dd>
                </div>
                <div className="kv-row">
                  <dt>Detection count</dt>
                  <dd>{frame.detection_count}</dd>
                </div>
                <div className="kv-row">
                  <dt>Raw filename</dt>
                  <dd>{frame.raw_filename ?? 'none'}</dd>
                </div>
              </dl>

              <div className="inspector-head">
                <h2>Detected objects</h2>
                <span className="inspector-hint">Class · Score · Bounds</span>
              </div>
              {detailLoading ? (
                <div className="empty-detections">Loading detected objects…</div>
              ) : detailError ? (
                <div className="empty-detections">
                  <p>Detected objects unavailable: {detailError}</p>
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setDetailRetryNonce((value) => value + 1)}
                  >
                    Retry
                  </button>
                </div>
              ) : detections.length === 0 ? (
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
                              <span className="class-id">#{detection.class_id}</span>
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
            </div>

            <div className="inspector-footer">
              <a
                href={buildFrameDetailHash(frame.id, {
                  filters: {
                    ...EMPTY_FILTERS,
                    camera: filters.camera,
                    label: filters.label,
                  },
                  cursor: null,
                })}
                className="btn btn-secondary btn-block"
              >
                <span>Open in Frame Detail</span>
                <ArrowRightIcon />
              </a>
            </div>
          </>
        ) : (
          <div>
            <div className="inspector-head">
              <h2>Snapshot metadata</h2>
            </div>
            <div className="empty-detections">No snapshot loaded.</div>
          </div>
        )}
      </aside>
    </main>
  );
}
