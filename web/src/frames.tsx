import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { errorMessage, fetchFrames } from './api';
import { FrameImage } from './frame-image';
import {
  formatUtcTime,
  nsToUtcInput,
  presetRange,
  utcInputToNs,
  type TimePreset,
} from './time';
import type { CameraSummary, FrameSummary } from './types';
import {
  buildFrameDetailHash,
  buildFramesHash,
  DEFAULT_LIMIT,
  EMPTY_FILTERS,
  PAGE_SIZE_OPTIONS,
  replaceHash,
  type FrameFilters,
  type FramesRouteState,
} from './url';

interface FramesBrowserProps {
  state: FramesRouteState;
  cameras: CameraSummary[];
  labels: string[];
  optionsError: string | null;
  onNavigate: (hash: string) => void;
  onResultFrames: (frames: FrameSummary[]) => void;
  onHashPersisted: (hash: string) => void;
}

type TimePresetSelection = TimePreset | 'custom';

interface FilterDraft {
  camera: string;
  label: string;
  preset: TimePresetSelection;
  fromInput: string;
  toInput: string;
  limit: number;
}

function draftFromFilters(filters: FrameFilters): FilterDraft {
  const hasRange = Boolean(filters.fromUnixNs || filters.toUnixNs);
  return {
    camera: filters.camera,
    label: filters.label,
    preset: hasRange ? 'custom' : 'all',
    fromInput: nsToUtcInput(filters.fromUnixNs),
    toInput: nsToUtcInput(filters.toUnixNs),
    limit: filters.limit,
  };
}

function withCurrentOption(options: string[], current: string): string[] {
  if (!current || options.includes(current)) {
    return options;
  }
  return [current, ...options];
}

function FrameCard({ frame }: { frame: FrameSummary }) {
  return (
    <article className="frame-card">
      <a
        className="frame-card-link"
        href={buildFrameDetailHash(frame.id)}
        aria-label={`Open frame ${frame.id} from ${frame.camera_id}`}
      >
        <div className="frame-card-media">
          <FrameImage
            src={`/frames/${frame.id}/image`}
            alt={`Annotated saved frame ${frame.id} from ${frame.camera_id}`}
          />
        </div>
        <div className="frame-card-body">
          <div className="frame-card-topline">
            <span className="badge camera-badge">{frame.camera_id}</span>
            {frame.raw_filename ? (
              <span className="badge raw-badge" title={frame.raw_filename}>
                Raw available
              </span>
            ) : null}
          </div>
          <time className="frame-time" dateTime={frame.timestamp} title={frame.timestamp}>
            {formatUtcTime(frame.timestamp)}
          </time>
          <div className="frame-filename">{frame.filename}</div>
          <div className="frame-meta">
            {frame.detection_count} {frame.detection_count === 1 ? 'detection' : 'detections'} ·{' '}
            {frame.width}×{frame.height}
          </div>
        </div>
      </a>
    </article>
  );
}

export function FramesBrowser({
  state,
  cameras,
  labels,
  optionsError,
  onNavigate,
  onResultFrames,
  onHashPersisted,
}: FramesBrowserProps) {
  const { filters, cursor } = state;
  const [draft, setDraft] = useState<FilterDraft>(() => draftFromFilters(filters));
  const [formError, setFormError] = useState<string | null>(null);
  const [frames, setFrames] = useState<FrameSummary[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loadedCursor, setLoadedCursor] = useState<string | null>(cursor);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);
  const requestRef = useRef(0);
  const moreControllerRef = useRef<AbortController | null>(null);

  useEffect(() => {
    setDraft(draftFromFilters(filters));
    setFormError(null);
  }, [
    filters.camera,
    filters.label,
    filters.fromUnixNs,
    filters.toUnixNs,
    filters.limit,
  ]);

  useEffect(() => {
    const controller = new AbortController();
    const requestId = ++requestRef.current;
    moreControllerRef.current?.abort();
    moreControllerRef.current = null;
    setLoading(true);
    setLoadingMore(false);
    setError(null);
    setFrames([]);
    setHasMore(false);
    setNextCursor(null);
    setLoadedCursor(cursor);
    onResultFrames([]);
    fetchFrames(
      {
        camera: filters.camera,
        label: filters.label,
        fromUnixNs: filters.fromUnixNs,
        toUnixNs: filters.toUnixNs,
        limit: filters.limit,
      },
      cursor,
      controller.signal,
    )
      .then((page) => {
        if (requestId !== requestRef.current) {
          return;
        }
        setFrames(page.frames);
        setHasMore(page.has_more);
        setNextCursor(page.next_cursor);
        setLoading(false);
        onResultFrames(page.frames);
      })
      .catch((requestError: unknown) => {
        if (controller.signal.aborted || requestId !== requestRef.current) {
          return;
        }
        setError(errorMessage(requestError));
        setLoading(false);
      });
    return () => {
      controller.abort();
      moreControllerRef.current?.abort();
      moreControllerRef.current = null;
      requestRef.current += 1;
    };
  }, [
    filters.camera,
    filters.label,
    filters.fromUnixNs,
    filters.toUnixNs,
    filters.limit,
    cursor,
    retryNonce,
    onResultFrames,
  ]);

  const cameraOptions = useMemo(
    () => withCurrentOption(cameras.map((camera) => camera.camera_id), draft.camera),
    [cameras, draft.camera],
  );
  const labelOptions = useMemo(
    () => withCurrentOption(labels, draft.label),
    [labels, draft.label],
  );
  const limitOptions = useMemo(() => {
    if (PAGE_SIZE_OPTIONS.includes(draft.limit)) {
      return PAGE_SIZE_OPTIONS;
    }
    return [...PAGE_SIZE_OPTIONS, draft.limit].sort((left, right) => left - right);
  }, [draft.limit]);

  function applyFilters(event: Event) {
    event.preventDefault();
    let fromUnixNs = '';
    let toUnixNs = '';
    if (draft.preset === 'custom') {
      const parsedFrom = utcInputToNs(draft.fromInput);
      const parsedTo = utcInputToNs(draft.toInput);
      if (parsedFrom === null || parsedTo === null) {
        setFormError('Enter valid UTC dates as YYYY-MM-DDTHH:MM:SS.');
        return;
      }
      if (parsedFrom && parsedTo && BigInt(parsedFrom) > BigInt(parsedTo)) {
        setFormError('The From time must not be after the To time.');
        return;
      }
      fromUnixNs = parsedFrom;
      toUnixNs = parsedTo;
    } else {
      const range = presetRange(draft.preset);
      fromUnixNs = range.fromUnixNs;
      toUnixNs = range.toUnixNs;
    }
    setFormError(null);
    const nextFilters: FrameFilters = {
      camera: draft.camera.trim(),
      label: draft.label.trim(),
      fromUnixNs,
      toUnixNs,
      limit: draft.limit,
    };
    const hash = buildFramesHash({ filters: nextFilters, cursor: null });
    onResultFrames([]);
    onNavigate(hash);
  }

  function clearFilters() {
    setFormError(null);
    setDraft(draftFromFilters({ ...EMPTY_FILTERS, limit: DEFAULT_LIMIT }));
    onNavigate(buildFramesHash({ filters: { ...EMPTY_FILTERS }, cursor: null }));
  }

  async function loadMore() {
    if (loading || loadingMore || !hasMore || !nextCursor) {
      return;
    }
    const cursorToUse = nextCursor;
    const filtersToUse = filters;
    const controller = new AbortController();
    moreControllerRef.current?.abort();
    moreControllerRef.current = controller;
    const requestId = ++requestRef.current;
    setLoadingMore(true);
    setError(null);
    try {
      const page = await fetchFrames(filtersToUse, cursorToUse, controller.signal);
      if (requestId !== requestRef.current) {
        return;
      }
      const seen = new Set(frames.map((frame) => frame.id));
      const merged = [...frames, ...page.frames.filter((frame) => !seen.has(frame.id))];
      setFrames(merged);
      onResultFrames(merged);
      setHasMore(page.has_more);
      setNextCursor(page.next_cursor);
      setLoadedCursor(cursorToUse);
      const hash = buildFramesHash({ filters: filtersToUse, cursor: cursorToUse });
      replaceHash(hash);
      onHashPersisted(hash);
    } catch (requestError: unknown) {
      if (controller.signal.aborted || requestId !== requestRef.current) {
        return;
      }
      setError(errorMessage(requestError));
    } finally {
      if (requestId === requestRef.current) {
        setLoadingMore(false);
        if (moreControllerRef.current === controller) {
          moreControllerRef.current = null;
        }
      }
    }
  }

  const hasLoadedCursor = Boolean(loadedCursor);

  return (
    <section className="panel">
      <div className="panel-heading">
        <div>
          <h2>Frames</h2>
          <p className="muted">
            Indexed saved detection frames, newest first. No numbered pages: use cursor paging.
          </p>
        </div>
        <span className="count-pill">{frames.length} loaded</span>
      </div>

      <form className="filters" onSubmit={applyFilters}>
        <div className="filter-grid">
          <div className="field">
            <label htmlFor="filter-camera">Camera</label>
            <select
              id="filter-camera"
              value={draft.camera}
              onChange={(event) =>
                setDraft((current) => ({
                  ...current,
                  camera: (event.currentTarget as HTMLSelectElement).value,
                }))
              }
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
            <label htmlFor="filter-label">Label</label>
            <select
              id="filter-label"
              value={draft.label}
              onChange={(event) =>
                setDraft((current) => ({
                  ...current,
                  label: (event.currentTarget as HTMLSelectElement).value,
                }))
              }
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
            <label htmlFor="filter-time">UTC time range</label>
            <select
              id="filter-time"
              value={draft.preset}
              onChange={(event) => {
                const value = (event.currentTarget as HTMLSelectElement)
                  .value as TimePresetSelection;
                setDraft((current) => ({ ...current, preset: value }));
              }}
            >
              <option value="all">Any time</option>
              <option value="15m">Last 15 minutes</option>
              <option value="1h">Last hour</option>
              <option value="24h">Last 24 hours</option>
              <option value="7d">Last 7 days</option>
              <option value="custom">Custom UTC range</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="filter-limit">Page size</label>
            <select
              id="filter-limit"
              value={draft.limit}
              onChange={(event) =>
                setDraft((current) => ({
                  ...current,
                  limit: Number((event.currentTarget as HTMLSelectElement).value),
                }))
              }
            >
              {limitOptions.map((limit) => (
                <option key={limit} value={limit}>
                  {limit}
                </option>
              ))}
            </select>
          </div>
          {draft.preset === 'custom' ? (
            <>
              <div className="field">
                <label htmlFor="filter-from">From (UTC)</label>
                <input
                  id="filter-from"
                  type="datetime-local"
                  step="1"
                  value={draft.fromInput}
                  onInput={(event) =>
                    setDraft((current) => ({
                      ...current,
                      fromInput: (event.currentTarget as HTMLInputElement).value,
                    }))
                  }
                />
              </div>
              <div className="field">
                <label htmlFor="filter-to">To (UTC)</label>
                <input
                  id="filter-to"
                  type="datetime-local"
                  step="1"
                  value={draft.toInput}
                  onInput={(event) =>
                    setDraft((current) => ({
                      ...current,
                      toInput: (event.currentTarget as HTMLInputElement).value,
                    }))
                  }
                />
              </div>
            </>
          ) : null}
        </div>
        <div className="filter-actions">
          <button type="button" className="button-secondary" onClick={clearFilters}>
            Clear
          </button>
          <button type="submit" className="button-primary">
            Apply
          </button>
        </div>
        {formError ? (
          <p className="form-error" role="alert">
            {formError}
          </p>
        ) : null}
        {optionsError ? (
          <p className="muted small">
            Camera and label suggestions are unavailable ({optionsError}). Filters still work.
          </p>
        ) : null}
      </form>

      {loading ? (
        <div className="state-card" role="status">
          <h3>Loading frames…</h3>
          <p className="muted">Querying the read-only index.</p>
        </div>
      ) : error && frames.length === 0 ? (
        <div className="state-card error-card" role="alert">
          <h3>Could not load frames</h3>
          <p>{error}</p>
          <button
            type="button"
            className="button-primary"
            onClick={() => setRetryNonce((value) => value + 1)}
          >
            Retry
          </button>
        </div>
      ) : frames.length === 0 ? (
        <div className="state-card">
          <h3>No saved frames found</h3>
          <p className="muted">No indexed frames match the current filters.</p>
          <button type="button" className="button-secondary" onClick={clearFilters}>
            Clear filters
          </button>
        </div>
      ) : (
        <>
          {error ? (
            <div className="error-banner" role="alert">
              <p>Loading more frames failed: {error}</p>
              <button
                type="button"
                className="button-secondary"
                onClick={() => void loadMore()}
              >
                Retry
              </button>
            </div>
          ) : null}
          <div className="frames-grid">
            {frames.map((frame) => (
              <FrameCard key={frame.id} frame={frame} />
            ))}
          </div>
          <div className="pagination">
            {hasLoadedCursor ? (
              <button
                type="button"
                className="button-secondary"
                onClick={() =>
                  onNavigate(buildFramesHash({ filters, cursor: null }))
                }
              >
                Back to newest page
              </button>
            ) : (
              <span />
            )}
            {hasMore && nextCursor ? (
              <button
                type="button"
                className="button-primary"
                disabled={loadingMore}
                onClick={() => void loadMore()}
              >
                {loadingMore ? 'Loading more…' : 'Load more'}
              </button>
            ) : (
              <span className="muted small">End of results</span>
            )}
          </div>
        </>
      )}
    </section>
  );
}
