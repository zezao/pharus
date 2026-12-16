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
  type FrameSort,
  type FramesRouteState,
} from './url';

interface FramesBrowserProps {
  state: FramesRouteState;
  cameras: CameraSummary[];
  labels: string[];
  optionsError: string | null;
  onNavigate: (hash: string) => void;
  onResultFrames: (frames: FrameSummary[]) => void;
}

type TimePresetSelection = TimePreset | 'custom';

interface FilterDraft {
  camera: string;
  label: string;
  preset: TimePresetSelection;
  fromInput: string;
  toInput: string;
  limit: number;
  sort: FrameSort;
}

const TIME_PRESETS: { value: TimePreset; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: '15m', label: '15m' },
  { value: '1h', label: '1h' },
  { value: '24h', label: '24h' },
  { value: '7d', label: '7d' },
];

function draftFromFilters(filters: FrameFilters): FilterDraft {
  const hasRange = Boolean(filters.fromUnixNs || filters.toUnixNs);
  return {
    camera: filters.camera,
    label: filters.label,
    preset: hasRange ? 'custom' : 'all',
    fromInput: nsToUtcInput(filters.fromUnixNs),
    toInput: nsToUtcInput(filters.toUnixNs),
    limit: filters.limit,
    sort: filters.sort,
  };
}

function withCurrentOption(options: string[], current: string): string[] {
  if (!current || options.includes(current)) {
    return options;
  }
  return [current, ...options];
}

function WarningIcon() {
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
      <path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z" />
      <path d="M12 9v4" />
      <path d="M12 17h.01" />
    </svg>
  );
}

function EmptyIcon() {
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
      <path d="M13.013 3H2l8 9.46V19l4 2v-8.54l.9-1.055" />
      <path d="m22 3-5 5" />
      <path d="m17 3 5 5" />
    </svg>
  );
}

function FrameCard({
  frame,
  detailHash,
  onImageError,
}: {
  frame: FrameSummary;
  detailHash: string;
  onImageError: (id: number) => void;
}) {
  const detLabel = `${frame.detection_count} ${
    frame.detection_count === 1 ? 'detection' : 'detections'
  }`;
  return (
    <a
      className="frame-card"
      href={detailHash}
      aria-label={`Open frame ${frame.id} from ${frame.camera_id}`}
    >
      <div className="frame-thumb">
        <FrameImage
          src={`/frames/${frame.id}/image`}
          alt={`Annotated saved frame ${frame.id} from ${frame.camera_id}`}
          variant="card"
          onError={() => onImageError(frame.id)}
        />
        <span className="overlay-badge corner-tl">{frame.camera_id}</span>
        {frame.raw_filename ? (
          <span className="overlay-badge overlay-badge-raw corner-tr" title={frame.raw_filename}>
            RAW
          </span>
        ) : null}
      </div>
      <div className="frame-meta">
        <span className="frame-filename" title={frame.filename}>
          {frame.filename}
        </span>
        <span className="frame-meta-right">
          <time className="frame-time" dateTime={frame.timestamp} title={frame.timestamp}>
            {formatUtcTime(frame.timestamp).replace(/Z$/, ' UTC')}
          </time>
          <span className="det-badge" title={detLabel}>
            {frame.detection_count} det
          </span>
        </span>
      </div>
    </a>
  );
}

function FramesSkeleton() {
  return (
    <div className="frames-grid skeleton-grid" role="status" aria-label="Loading frames">
      <span className="sr-only">Loading frames…</span>
      {Array.from({ length: 6 }, (_, index) => (
        <div className="skeleton-card" key={index} aria-hidden="true">
          <div className="skeleton-media" />
          <div className="skeleton-footer">
            <div className="skeleton-bar skeleton-bar-filename" />
            <div className="skeleton-bar skeleton-bar-meta" />
          </div>
        </div>
      ))}
    </div>
  );
}

export function FramesBrowser({
  state,
  cameras,
  labels,
  optionsError,
  onNavigate,
  onResultFrames,
}: FramesBrowserProps) {
  const { filters, cursor } = state;
  const [draft, setDraft] = useState<FilterDraft>(() => draftFromFilters(filters));
  const draftRef = useRef<FilterDraft>(draft);
  const [activePreset, setActivePreset] = useState<TimePresetSelection>(draft.preset);
  const presetRangeRef = useRef<string | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [frames, setFrames] = useState<FrameSummary[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [total, setTotal] = useState<number | null>(null);
  const [loadedCursor, setLoadedCursor] = useState<string | null>(cursor);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);
  const [failedImages, setFailedImages] = useState<Set<number>>(() => new Set());
  const requestRef = useRef(0);
  const moreControllerRef = useRef<AbortController | null>(null);

  useEffect(() => {
    const next = draftFromFilters(filters);
    draftRef.current = next;
    setDraft(next);
    setFormError(null);
    const rangeKey = `${filters.fromUnixNs}|${filters.toUnixNs}`;
    if (presetRangeRef.current !== rangeKey) {
      presetRangeRef.current = null;
      setActivePreset(next.preset);
    }
  }, [
    filters.camera,
    filters.label,
    filters.fromUnixNs,
    filters.toUnixNs,
    filters.limit,
    filters.sort,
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
    setFailedImages(new Set());
    setHasMore(false);
    setNextCursor(null);
    setTotal(null);
    setLoadedCursor(cursor);
    onResultFrames([]);
    fetchFrames(
      {
        camera: filters.camera,
        label: filters.label,
        fromUnixNs: filters.fromUnixNs,
        toUnixNs: filters.toUnixNs,
        limit: filters.limit,
        sort: filters.sort,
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
        setTotal(typeof page.total === 'number' ? page.total : null);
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
    filters.sort,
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

  function submitDraft(next: FilterDraft): FrameFilters | null {
    let fromUnixNs = '';
    let toUnixNs = '';
    if (next.preset === 'custom') {
      const parsedFrom = utcInputToNs(next.fromInput);
      const parsedTo = utcInputToNs(next.toInput);
      if (parsedFrom === null || parsedTo === null) {
        setFormError(
          'Enter valid UTC dates as YYYY-MM-DD HH:MM:SS UTC or YYYY-MM-DDTHH:MM:SS.',
        );
        return null;
      }
      if (parsedFrom && parsedTo && BigInt(parsedFrom) > BigInt(parsedTo)) {
        setFormError('The From time must not be after the To time.');
        return null;
      }
      fromUnixNs = parsedFrom;
      toUnixNs = parsedTo;
    } else {
      const range = presetRange(next.preset);
      fromUnixNs = range.fromUnixNs;
      toUnixNs = range.toUnixNs;
    }
    setFormError(null);
    const nextFilters: FrameFilters = {
      camera: next.camera.trim(),
      label: next.label.trim(),
      fromUnixNs,
      toUnixNs,
      limit: next.limit,
      sort: next.sort,
    };
    const hash = buildFramesHash({ filters: nextFilters, cursor: null });
    onResultFrames([]);
    onNavigate(hash);
    return nextFilters;
  }

  function updateDraft(patch: Partial<FilterDraft>) {
    const next = { ...draftRef.current, ...patch };
    draftRef.current = next;
    setDraft(next);
    return next;
  }

  function updateDraftAndApply(patch: Partial<FilterDraft>) {
    submitDraft(updateDraft(patch));
  }

  function selectPreset(preset: TimePreset) {
    const next = updateDraft({ preset, fromInput: '', toInput: '' });
    const applied = submitDraft(next);
    if (!applied) {
      return;
    }
    presetRangeRef.current = `${applied.fromUnixNs}|${applied.toUnixNs}`;
    setActivePreset(preset);
  }

  function applyFilters(event: Event) {
    event.preventDefault();
    submitDraft(draftRef.current);
  }

  function clearFilters() {
    setFormError(null);
    presetRangeRef.current = null;
    setActivePreset('all');
    const next = draftFromFilters({ ...EMPTY_FILTERS, limit: DEFAULT_LIMIT });
    draftRef.current = next;
    setDraft(next);
    onNavigate(buildFramesHash({ filters: { ...EMPTY_FILTERS }, cursor: null }));
  }

  function markImageFailed(id: number) {
    setFailedImages((current) => {
      if (current.has(id)) {
        return current;
      }
      const next = new Set(current);
      next.add(id);
      return next;
    });
  }

  function backToNewest() {
    if (cursor === null) {
      setRetryNonce((value) => value + 1);
    }
    onNavigate(buildFramesHash({ filters, cursor: null }));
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
      if (typeof page.total === 'number') {
        setTotal(page.total);
      }
      setLoadedCursor(cursorToUse);
      const hash = buildFramesHash({ filters: filtersToUse, cursor: cursorToUse });
      replaceHash(hash);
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
  const loadedSummary =
    total !== null
      ? `Showing ${frames.length} of ${total} matching ${total === 1 ? 'frame' : 'frames'}`
      : `Showing ${frames.length} loaded ${frames.length === 1 ? 'frame' : 'frames'}`;
  const detailState: FramesRouteState = { filters, cursor: loadedCursor };

  return (
    <>
      <div className="title-strip">
        <div className="container title-strip-inner">
          <div className="title-group">
            <h1>Frames</h1>
            <p>
              Saved detection frames from the SQLite index,{' '}
              {filters.sort === 'oldest' ? 'oldest first' : 'newest first'}.
            </p>
          </div>
        </div>
      </div>

      <section aria-label="Frame filters" className="toolbar">
        <form className="container toolbar-inner" onSubmit={applyFilters}>
          <div className="toolbar-controls">
            <div className="field-group">
              <label htmlFor="filter-camera" className="field-label">
                Camera
              </label>
              <select
                id="filter-camera"
                className="field-select"
                value={draft.camera}
                onChange={(event) =>
                  updateDraftAndApply({
                    camera: (event.currentTarget as HTMLSelectElement).value,
                  })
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
            <div className="field-group">
              <label htmlFor="filter-label" className="field-label">
                Label
              </label>
              <select
                id="filter-label"
                className="field-select"
                value={draft.label}
                onChange={(event) =>
                  updateDraftAndApply({
                    label: (event.currentTarget as HTMLSelectElement).value,
                  })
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
            <div className="field-group">
              <label htmlFor="filter-sort" className="field-label">
                Sort
              </label>
              <select
                id="filter-sort"
                className="field-select"
                value={draft.sort}
                onChange={(event) =>
                  updateDraftAndApply({
                    sort: (event.currentTarget as HTMLSelectElement).value as FrameSort,
                  })
                }
              >
                <option value="newest">Newest first</option>
                <option value="oldest">Oldest first</option>
              </select>
            </div>
            <div className="seg-group" role="group" aria-label="UTC time presets">
              {TIME_PRESETS.map((preset) => (
                <button
                  key={preset.value}
                  type="button"
                  className="seg-btn"
                  aria-pressed={activePreset === preset.value}
                  onClick={() => selectPreset(preset.value)}
                >
                  {preset.label}
                </button>
              ))}
            </div>
            <div className="utc-range">
              <div className="utc-input-wrap">
                <label htmlFor="filter-from" className="field-label">
                  From (UTC)
                </label>
                <input
                  id="filter-from"
                  type="text"
                  className="utc-input"
                  value={draft.fromInput}
                  placeholder="YYYY-MM-DD HH:MM:SS UTC"
                  onInput={(event) => {
                    setFormError(null);
                    presetRangeRef.current = null;
                    setActivePreset('custom');
                    updateDraft({
                      preset: 'custom',
                      fromInput: (event.currentTarget as HTMLInputElement).value,
                    });
                  }}
                  onChange={() => submitDraft(draftRef.current)}
                />
              </div>
              <div className="utc-input-wrap">
                <label htmlFor="filter-to" className="field-label">
                  To (UTC)
                </label>
                <input
                  id="filter-to"
                  type="text"
                  className="utc-input"
                  value={draft.toInput}
                  placeholder="YYYY-MM-DD HH:MM:SS UTC"
                  onInput={(event) => {
                    setFormError(null);
                    presetRangeRef.current = null;
                    setActivePreset('custom');
                    updateDraft({
                      preset: 'custom',
                      toInput: (event.currentTarget as HTMLInputElement).value,
                    });
                  }}
                  onChange={() => submitDraft(draftRef.current)}
                />
              </div>
            </div>
            <div className="field-group">
              <label htmlFor="filter-limit" className="field-label">
                Page size
              </label>
              <select
                id="filter-limit"
                className="field-select"
                value={draft.limit}
                onChange={(event) =>
                  updateDraftAndApply({
                    limit: Number((event.currentTarget as HTMLSelectElement).value),
                  })
                }
              >
                {limitOptions.map((limit) => (
                  <option key={limit} value={limit}>
                    {limit}
                  </option>
                ))}
              </select>
            </div>
          </div>
          <div className="toolbar-actions">
            <button type="button" className="btn btn-secondary" onClick={clearFilters}>
              Clear
            </button>
            <button type="submit" className="btn btn-primary">
              Apply
            </button>
          </div>
          {formError ? (
            <p className="form-error toolbar-message" role="alert">
              {formError}
            </p>
          ) : null}
          {optionsError ? (
            <p className="muted small toolbar-message">
              Camera and label suggestions are unavailable ({optionsError}). Filters still work.
            </p>
          ) : null}
        </form>
      </section>

      <main className="container main-wrap">
        {loading ? (
          <FramesSkeleton />
        ) : error && frames.length === 0 ? (
          <div className="state-card error-card" role="alert">
            <h3>Could not load frames</h3>
            <p>{error}</p>
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => setRetryNonce((value) => value + 1)}
            >
              Retry
            </button>
          </div>
        ) : frames.length === 0 ? (
          <section aria-label="No matching frames" className="empty-state">
            <EmptyIcon />
            <div>
              <h2>No frames match these filters</h2>
              <p>Adjust camera, label, or UTC time range to inspect saved detections.</p>
            </div>
            <button type="button" className="btn btn-primary" onClick={clearFilters}>
              Clear filters
            </button>
          </section>
        ) : (
          <>
            {failedImages.size > 0 ? (
              <div className="banner banner-warning" role="alert">
                <div className="banner-left">
                  <WarningIcon />
                  <span>
                    Image serving may be disabled (<span className="mono">api.serve_images = false</span>
                    ) or one or more frame files are missing or pruned. Metadata remains available.
                  </span>
                </div>
              </div>
            ) : null}
            {error ? (
              <div className="error-banner" role="alert">
                <p>Loading more frames failed: {error}</p>
                <button type="button" className="btn btn-secondary" onClick={() => void loadMore()}>
                  Retry
                </button>
              </div>
            ) : null}
            <section className="frames-grid" aria-label="Saved detection frames">
              {frames.map((frame) => (
                <FrameCard
                  key={frame.id}
                  frame={frame}
                  detailHash={buildFrameDetailHash(frame.id, detailState)}
                  onImageError={markImageFailed}
                />
              ))}
            </section>
            <footer className="pagination-footer">
              <span className="mono loaded-summary">{loadedSummary}</span>
              <div className="pagination-actions">
                {hasLoadedCursor ? (
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={backToNewest}
                  >
                    Back to newest
                  </button>
                ) : null}
                {hasMore && nextCursor ? (
                  <button
                    type="button"
                    className="btn btn-secondary"
                    disabled={loadingMore}
                    onClick={() => void loadMore()}
                  >
                    {loadingMore ? 'Loading more…' : 'Load more'}
                  </button>
                ) : (
                  <span className="muted small">End of results</span>
                )}
              </div>
            </footer>
          </>
        )}
      </main>
    </>
  );
}
