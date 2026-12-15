import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { errorMessage, fetchLatestFrame } from './api';
import { FrameImage } from './frame-image';
import { formatUtcTime } from './time';
import type { CameraSummary, FrameSummary } from './types';
import {
  buildFrameDetailHash,
  buildLatestHash,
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

  return (
    <section className="panel">
      <div className="panel-heading">
        <div>
          <h2>Latest saved frame</h2>
          <p className="muted">
            Newest saved detection frame — not live video. Polls the existing read-only frames
            endpoint.
          </p>
        </div>
      </div>

      <div className="latest-filters filters">
        <div className="filter-grid">
          <div className="field">
            <label htmlFor="latest-camera">Camera</label>
            <select
              id="latest-camera"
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
          <div className="field">
            <label htmlFor="latest-label">Label</label>
            <select
              id="latest-label"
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
          <div className="field">
            <label htmlFor="latest-interval">Auto-refresh</label>
            <select
              id="latest-interval"
              value={intervalSeconds}
              onChange={(event) =>
                setIntervalSeconds(Number((event.currentTarget as HTMLSelectElement).value))
              }
            >
              <option value={0}>Off</option>
              {REFRESH_INTERVALS.map((seconds) => (
                <option key={seconds} value={seconds}>
                  {seconds} seconds
                </option>
              ))}
            </select>
          </div>
          <div className="field field-action">
            <span className="field-label">Manual</span>
            <button
              type="button"
              className="button-primary"
              disabled={busy}
              onClick={() => void load(false)}
            >
              {busy ? 'Refreshing…' : 'Refresh now'}
            </button>
          </div>
        </div>
        <p className="muted small latest-status" role="status">
          {intervalSeconds > 0
            ? hidden
              ? 'Auto-refresh paused while the tab is hidden.'
              : `Auto-refresh every ${intervalSeconds}s.`
            : 'Auto-refresh is off.'}
          {lastUpdated ? ` Last updated ${formatUtcTime(lastUpdated)}.` : ''}
        </p>
      </div>

      {error ? (
        <div className="error-banner" role="alert">
          <p>
            {frame
              ? `Refresh failed; showing the last good frame. ${error}`
              : `Could not load the latest frame: ${error}`}
          </p>
          <button
            type="button"
            className="button-secondary"
            onClick={() => {
              if (frame) {
                void load(false);
              } else {
                setRetryNonce((value) => value + 1);
              }
            }}
          >
            Retry
          </button>
        </div>
      ) : null}

      {initialLoading && !frame ? (
        <div className="state-card" role="status">
          <h3>Loading latest saved frame…</h3>
          <p className="muted">Not a live stream; this is the newest indexed snapshot.</p>
        </div>
      ) : !frame ? (
        <div className="state-card">
          <h3>No saved frames yet</h3>
          <p className="muted">No indexed frames match these filters.</p>
        </div>
      ) : (
        <div className="latest-layout">
          <div className="latest-viewer">
            <FrameImage
              key={frame.id}
              src={`/frames/${frame.id}/image`}
              alt={`Newest saved frame ${frame.id} from ${frame.camera_id}`}
            />
          </div>
          <div className="info-card latest-info">
            <div className="frame-card-topline">
              <span className="badge camera-badge">{frame.camera_id}</span>
              {frame.raw_filename ? (
                <span className="badge raw-badge" title={frame.raw_filename}>
                  Raw available
                </span>
              ) : null}
            </div>
            <h3>Frame {frame.id}</h3>
            <dl className="metadata-grid">
              <div>
                <dt>UTC timestamp</dt>
                <dd>
                  <time dateTime={frame.timestamp} title={frame.timestamp}>
                    {formatUtcTime(frame.timestamp)}
                  </time>
                </dd>
              </div>
              <div>
                <dt>Filename</dt>
                <dd className="mono">{frame.filename}</dd>
              </div>
              <div>
                <dt>Detections</dt>
                <dd>{frame.detection_count}</dd>
              </div>
              <div>
                <dt>Dimensions</dt>
                <dd>
                  {frame.width}×{frame.height}
                </dd>
              </div>
            </dl>
            <a href={buildFrameDetailHash(frame.id)} className="button-link">
              Open frame details
            </a>
            <p className="muted small">
              This view shows the newest saved detection frame, not a live camera feed.
            </p>
          </div>
        </div>
      )}
    </section>
  );
}
