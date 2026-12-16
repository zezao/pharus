import { describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/preact';
import { App } from './app';
import { FrameDetailView } from './frame-detail';
import type { FrameDetail, FrameList, FrameSummary, PharusConfig } from './types';

function jsonResponse(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  } as Response;
}

function frameSummary(overrides: Partial<FrameSummary> = {}): FrameSummary {
  return {
    id: 1,
    camera_id: 'cam0',
    filename: 'frame00000001.jpg',
    raw_filename: null,
    timestamp: '2023-11-14T22:13:20.000000000Z',
    timestamp_unix_ns: 1700000000000000000,
    width: 640,
    height: 360,
    detection_count: 1,
    ...overrides,
  };
}

function framePage(
  frames: FrameSummary[],
  options: {
    hasMore?: boolean;
    nextCursor?: string | null;
    limit?: number;
    total?: number | null;
  } = {},
): FrameList {
  return {
    frames,
    limit: options.limit ?? 48,
    offset: 0,
    count: frames.length,
    has_more: options.hasMore ?? false,
    next_cursor: options.nextCursor ?? null,
    total: options.total === undefined ? frames.length : options.total,
  };
}

function frameDetail(overrides: Partial<FrameDetail> = {}): FrameDetail {
  return {
    id: 1,
    camera_id: 'cam0',
    filename: 'frame00000001.jpg',
    raw_filename: null,
    timestamp: '2023-11-14T22:13:20.000000000Z',
    timestamp_unix_ns: 1700000000000000000,
    width: 640,
    height: 360,
    detections: [
      {
        label: 'person',
        class_id: 0,
        score: 0.912,
        box: { x: 10, y: 20, width: 30, height: 40 },
        normalized_box: { xmin: 0.1, ymin: 0.2, xmax: 0.3, ymax: 0.4 },
      },
    ],
    ...overrides,
  };
}

function sampleConfig(): PharusConfig {
  return {
    detector: {
      backend: 'edgetpu',
      device: 'usb',
      model: '/models/yolov5s-int8-96_edgetpu.tflite',
      labels: '/models/coco_labels.txt',
      score_threshold: 0.25,
      shared_key: 'pharus-demo',
      input_width: null,
      input_height: null,
      decoder_mode: 'yolov5',
      output_order: null,
      output_type: 'uint8',
      output_scale: 0.009883733,
      output_zero_point: 3,
      decoder_option3: null,
      gate_score_tensor: null,
      gate: false,
    },
    output: {
      root: '/tmp/pharus-demo/detections',
      jpeg_quality: 85,
      naming: 'counter',
      display: true,
      display_mode: 'tiled',
      display_sink: 'ximagesink',
      display_columns: null,
      max_files_per_camera: null,
      retention_days: null,
      cooldown_seconds: null,
      metadata: true,
      label_filter: ['person', 'car'],
      raw_frames: true,
    },
    supervision: { stall_timeout_seconds: 15, stats_interval_seconds: 60 },
    pipeline: { compositor_latency_ms: 100 },
    metrics: { enabled: false, bind: '127.0.0.1:9100', event_queue_capacity: 256 },
    index: { enabled: true, path: '/tmp/pharus-demo/pharus-index.sqlite3' },
    api: {
      enabled: true,
      bind: '127.0.0.1:8080',
      max_connections: 16,
      request_timeout_ms: 2000,
      default_limit: 50,
      max_limit: 200,
      serve_images: true,
      serve_ui: true,
    },
    motion: {
      enabled: false,
      analysis_width: 64,
      analysis_height: 48,
      pixel_threshold: 25,
      min_changed_ratio: 0.02,
      hold_seconds: 2,
      evaluation_interval_ms: 0,
    },
    tracking: {
      enabled: true,
      iou_threshold: 0.3,
      max_age: 5,
      min_hits: 2,
      max_tracks: 64,
    },
    cameras: [
      {
        id: 'crowded',
        uri: 'rtsp://127.0.0.1:8554/crowded',
        detect_fps: 2,
        width: 640,
        height: 360,
        loop: false,
      },
      {
        id: 'pedestrians',
        uri: 'rtsp://127.0.0.1:8555/pedestrians',
        detect_fps: 2,
        width: 640,
        height: 360,
        loop: false,
      },
    ],
  };
}

type FetchHandler = (url: string, init?: RequestInit) => Response | Promise<Response>;

function installFetch(handler: FetchHandler) {
  const mock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url =
      typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
    return handler(url, init);
  });
  vi.stubGlobal('fetch', mock);
  return mock;
}

function baseHandler(
  overrides: Partial<Record<string, () => Response | Promise<Response>>> = {},
): FetchHandler {
  return (url) => {
    if (overrides['/health'] && url === '/health') {
      return overrides['/health']();
    }
    if (overrides['/cameras'] && url === '/cameras') {
      return overrides['/cameras']();
    }
    if (overrides['/labels'] && url === '/labels') {
      return overrides['/labels']();
    }
    if (overrides['/config'] && url === '/config') {
      return overrides['/config']();
    }
    if (url === '/health') {
      return jsonResponse({ status: 'ok', version: '1.2.3', frames: 9, detections: 14 });
    }
    if (url === '/cameras') {
      return jsonResponse({
        cameras: [
          {
            camera_id: 'cam0',
            frame_count: 5,
            latest_timestamp: '2023-11-14T22:13:20.000000000Z',
            latest_timestamp_unix_ns: 1700000000000000000,
          },
          {
            camera_id: 'cam1',
            frame_count: 4,
            latest_timestamp: '2023-11-14T22:13:19.000000000Z',
            latest_timestamp_unix_ns: 1699999999000000000,
          },
        ],
      });
    }
    if (url === '/labels') {
      return jsonResponse({ labels: ['car', 'person'] });
    }
    if (url === '/config') {
      return jsonResponse({ config: sampleConfig() });
    }
    return jsonResponse({ error: { code: 'not_found', message: 'route not found' } }, 404);
  };
}

async function flushPromises(rounds = 12) {
  for (let pass = 0; pass < 3; pass += 1) {
    await act(async () => {
      for (let index = 0; index < rounds; index += 1) {
        await Promise.resolve();
      }
    });
  }
}

function resetLocation(hash: string) {
  window.history.replaceState(null, '', '/');
  window.history.replaceState(null, '', hash);
}

describe('Pharus web UI', () => {
  it('renders the dark-first shell, toggles theme, loads frames, and updates filter state in the URL', async () => {
    resetLocation('/#/frames');
    window.localStorage.clear();
    document.documentElement.dataset.theme = '';
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url.startsWith('/frames?')) {
        return jsonResponse(
          framePage([
            frameSummary({
              id: 5,
              filename: 'frame00000005.jpg',
              raw_filename: 'frame00000005_raw.jpg',
              detection_count: 3,
            }),
            frameSummary({
              id: 6,
              filename: 'frame00000006.jpg',
              raw_filename: null,
              camera_id: 'cam1',
            }),
          ]),
        );
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(document.documentElement.dataset.theme).toBe('dark');
    fireEvent.click(screen.getByRole('button', { name: 'Switch to light theme' }));
    expect(document.documentElement.dataset.theme).toBe('light');
    expect(window.localStorage.getItem('pharus-theme')).toBe('light');
    expect(screen.getByRole('button', { name: 'Switch to dark theme' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Switch to dark theme' }));
    expect(document.documentElement.dataset.theme).toBe('dark');
    expect(window.localStorage.getItem('pharus-theme')).toBe('dark');

    expect(
      screen.getByRole('img', { name: /Pharus Bounding-Box Beacon logo/i }),
    ).toBeTruthy();
    expect(await screen.findByText(/v1\.2\.3/)).toBeTruthy();
    expect(await screen.findByText('Index healthy')).toBeTruthy();
    expect(screen.getByText('9 frames')).toBeTruthy();
    expect(screen.getByText('14 detections')).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Frames' }).getAttribute('aria-current')).toBe(
      'page',
    );
    expect(screen.getByRole('link', { name: 'Latest' })).toBeTruthy();
    expect(
      screen.getByText('Saved detection frames from the SQLite index, newest first.'),
    ).toBeTruthy();

    expect(await screen.findByText('frame00000005.jpg')).toBeTruthy();
    expect(screen.getAllByText('RAW')).toHaveLength(1);
    expect(screen.getAllByText('cam1').length).toBeGreaterThan(0);
    expect(screen.getByText('3 det')).toBeTruthy();
    expect(screen.getByText('Showing 2 of 2 matching frames')).toBeTruthy();
    expect(await screen.findByRole('option', { name: 'cam0' })).toBeTruthy();

    fireEvent.change(screen.getByLabelText('Camera'), { target: { value: 'cam0' } });
    fireEvent.change(screen.getByLabelText('Label'), { target: { value: 'person' } });
    fireEvent.change(screen.getByLabelText('Page size'), { target: { value: '12' } });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?camera=cam0&label=person&limit=12');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?camera=cam0&label=person&limit=12&include_total=true');
    });

    fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?limit=48&include_total=true');
    });
  });

  it('honors a stored light preference and survives unavailable storage', async () => {
    resetLocation('/#/frames');
    window.localStorage.setItem('pharus-theme', 'light');
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        return jsonResponse(framePage([]));
      }
      return baseHandler()(url, init);
    });
    const first = render(<App />);
    expect(document.documentElement.dataset.theme).toBe('light');
    expect(screen.getByRole('button', { name: 'Switch to dark theme' })).toBeTruthy();
    first.unmount();

    const getItem = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('storage blocked');
    });
    const setItem = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('storage blocked');
    });
    try {
      document.documentElement.dataset.theme = '';
      render(<App />);
      expect(document.documentElement.dataset.theme).toBe('dark');
      fireEvent.click(screen.getByRole('button', { name: 'Switch to light theme' }));
      expect(document.documentElement.dataset.theme).toBe('light');
    } finally {
      getItem.mockRestore();
      setItem.mockRestore();
    }
  });

  it('applies UTC presets and custom ranges in both accepted formats, and validates bad ranges', async () => {
    resetLocation('/#/frames');
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        return jsonResponse(framePage([]));
      }
      return baseHandler()(url, init);
    });
    const nowSpy = vi.spyOn(Date, 'now').mockReturnValue(1_700_000_000_000);

    render(<App />);
    const presetGroup = screen.getByRole('group', { name: 'UTC time presets' });
    const preset15m = within(presetGroup).getByRole('button', { name: '15m' });
    fireEvent.click(preset15m);
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    await waitFor(() => {
      expect(window.location.hash).toBe(
        '#/frames?from_unix_ns=1699999100000000000&to_unix_ns=1700000000000000000',
      );
    });
    expect(preset15m.getAttribute('aria-pressed')).toBe('true');
    nowSpy.mockRestore();

    fireEvent.input(screen.getByLabelText('From (UTC)'), {
      target: { value: '2023-11-14 22:00:00 UTC' },
    });
    fireEvent.input(screen.getByLabelText('To (UTC)'), {
      target: { value: '2023-11-14T22:15:00' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    await waitFor(() => {
      expect(window.location.hash).toBe(
        '#/frames?from_unix_ns=1699999200000000000&to_unix_ns=1700000100000000000',
      );
    });

    fireEvent.input(screen.getByLabelText('From (UTC)'), {
      target: { value: '2023-11-14T22:30:00' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(await screen.findByText('The From time must not be after the To time.')).toBeTruthy();
    expect(window.location.hash).toBe(
      '#/frames?from_unix_ns=1699999200000000000&to_unix_ns=1700000100000000000',
    );

    fireEvent.input(screen.getByLabelText('From (UTC)'), {
      target: { value: '2023-02-30 00:00:00 UTC' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(
      await screen.findByText(
        'Enter valid UTC dates as YYYY-MM-DD HH:MM:SS UTC or YYYY-MM-DDTHH:MM:SS.',
      ),
    ).toBeTruthy();
  });

  it('keeps the selected UTC preset highlighted across toolbar changes', async () => {
    resetLocation('/#/frames');
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        return jsonResponse(framePage([]));
      }
      return baseHandler()(url, init);
    });
    const nowSpy = vi.spyOn(Date, 'now').mockReturnValue(1_700_000_000_000);

    render(<App />);
    const presetGroup = screen.getByRole('group', { name: 'UTC time presets' });
    const oneHour = within(presetGroup).getByRole('button', { name: '1h' });
    fireEvent.click(oneHour);
    await waitFor(() => {
      expect(window.location.hash).toBe(
        '#/frames?from_unix_ns=1699996400000000000&to_unix_ns=1700000000000000000',
      );
    });
    await waitFor(() => {
      expect(oneHour.getAttribute('aria-pressed')).toBe('true');
    });

    fireEvent.change(screen.getByLabelText('Sort'), { target: { value: 'oldest' } });
    await waitFor(() => {
      expect(window.location.hash).toBe(
        '#/frames?from_unix_ns=1699996400000000000&to_unix_ns=1700000000000000000&sort=oldest',
      );
    });
    expect(oneHour.getAttribute('aria-pressed')).toBe('true');

    const day = within(presetGroup).getByRole('button', { name: '24h' });
    fireEvent.click(day);
    await waitFor(() => {
      expect(day.getAttribute('aria-pressed')).toBe('true');
    });
    expect(oneHour.getAttribute('aria-pressed')).toBe('false');

    const all = within(presetGroup).getByRole('button', { name: 'All' });
    fireEvent.click(all);
    await waitFor(() => {
      expect(all.getAttribute('aria-pressed')).toBe('true');
    });
    nowSpy.mockRestore();
  });

  it('drives cursor pagination with next_cursor and preserves cursor state in the URL', async () => {
    resetLocation('/#/frames?camera=cam0&limit=2');
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url.includes('cursor=v1.next')) {
        return jsonResponse(
          framePage([frameSummary({ id: 4, filename: 'frame00000004.jpg', camera_id: 'cam0' })], {
            limit: 2,
            total: 2,
          }),
        );
      }
      if (url.startsWith('/frames?')) {
        return jsonResponse(
          framePage([frameSummary({ id: 5, filename: 'frame00000005.jpg', camera_id: 'cam0' })], {
            hasMore: true,
            nextCursor: 'v1.next',
            limit: 2,
            total: 2,
          }),
        );
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText('frame00000005.jpg')).toBeTruthy();
    expect(calls).toContain('/frames?camera=cam0&limit=2&include_total=true');
    expect(screen.queryByText(/page 2/i)).toBeNull();
    expect(screen.getByText('Showing 1 of 2 matching frames')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
    expect(await screen.findByText('frame00000004.jpg')).toBeTruthy();
    expect(screen.getByText('frame00000005.jpg')).toBeTruthy();
    await waitFor(() => {
      expect(window.location.hash).toContain('cursor=v1.next');
    });
    expect(calls).toContain('/frames?camera=cam0&limit=2&include_total=true&cursor=v1.next');
    expect(screen.getByText('Showing 2 of 2 matching frames')).toBeTruthy();
    expect(screen.getByText('End of results')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Back to newest' }));
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?camera=cam0&limit=2');
    });
    await waitFor(() => {
      expect(screen.queryByText('frame00000004.jpg')).toBeNull();
    });
    expect(screen.getByText('frame00000005.jpg')).toBeTruthy();
    expect(screen.getByText('Showing 1 of 2 matching frames')).toBeTruthy();
    expect(
      calls.filter((url) => url === '/frames?camera=cam0&limit=2&include_total=true').length,
    ).toBe(2);
  });

  it('applies toolbar select changes immediately without pressing Apply', async () => {
    resetLocation('/#/frames');
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url.startsWith('/frames?')) {
        return jsonResponse(framePage([frameSummary()]));
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText('frame00000001.jpg')).toBeTruthy();

    fireEvent.change(screen.getByLabelText('Sort'), { target: { value: 'oldest' } });
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?sort=oldest');
    });
    fireEvent.change(screen.getByLabelText('Label'), { target: { value: 'person' } });
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?label=person&sort=oldest');
    });
    fireEvent.change(screen.getByLabelText('Page size'), { target: { value: '12' } });
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?label=person&limit=12&sort=oldest');
    });
    await waitFor(() => {
      expect(calls).toContain(
        '/frames?label=person&limit=12&sort=oldest&include_total=true',
      );
    });
  });

  it('shows a loading skeleton, frame errors with retry, and an empty state', async () => {
    resetLocation('/#/frames');
    let attempts = 0;
    let resolveFrames: ((response: Response) => void) | null = null;
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        attempts += 1;
        if (attempts === 1) {
          return new Promise<Response>((resolve) => {
            resolveFrames = resolve;
          });
        }
        if (attempts === 2) {
          return jsonResponse(
            { error: { code: 'internal_error', message: 'index is unavailable' } },
            500,
          );
        }
        return jsonResponse(framePage([]));
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(screen.getByRole('status', { name: 'Loading frames' })).toBeTruthy();
    await act(async () => {
      resolveFrames?.(jsonResponse(framePage([])));
      for (let index = 0; index < 4; index += 1) {
        await Promise.resolve();
      }
    });
    expect(await screen.findByText('No frames match these filters')).toBeTruthy();

    fireEvent.change(screen.getByLabelText('Camera'), { target: { value: 'cam0' } });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(await screen.findByText('Could not load frames')).toBeTruthy();
    expect(screen.getByText('index is unavailable')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('No frames match these filters')).toBeTruthy();
  });

  it('shows an image-unavailable placeholder and honest banner when frame images fail', async () => {
    resetLocation('/#/frames');
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        return jsonResponse(
          framePage([
            frameSummary({
              id: 5,
              filename: 'frame00000005.jpg',
              raw_filename: 'frame00000005_raw.jpg',
            }),
            frameSummary({ id: 6, filename: 'frame00000006.jpg', raw_filename: null }),
          ]),
        );
      }
      return baseHandler()(url, init);
    });
    render(<App />);
    const image5 = await screen.findByAltText('Annotated saved frame 5 from cam0');
    expect(screen.getAllByText('RAW')).toHaveLength(1);
    fireEvent.error(image5);
    expect(await screen.findByText('No image available')).toBeTruthy();
    expect(screen.getByText(/Metadata remains available\./)).toBeTruthy();
    expect(screen.getAllByText('api.serve_images = false').length).toBeGreaterThan(0);
  });

  it('auto-refreshes latest without overlap, fetches detail for detected objects, pauses hidden, and keeps the last good frame', async () => {
    vi.useFakeTimers();
    resetLocation('/#/latest');
    const first = frameSummary({
      id: 1,
      filename: 'frame00000001.jpg',
      raw_filename: 'frame00000001_raw.jpg',
    });
    const second = frameSummary({ id: 2, filename: 'frame00000002.jpg' });
    let latestCalls = 0;
    let resolvePending: ((response: Response) => void) | null = null;
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url === '/frames?limit=1') {
        latestCalls += 1;
        if (latestCalls === 1) {
          return jsonResponse(framePage([first], { limit: 1 }));
        }
        if (latestCalls === 2) {
          return new Promise<Response>((resolve) => {
            resolvePending = resolve;
          });
        }
        return jsonResponse(
          { error: { code: 'internal_error', message: 'temporary failure' } },
          500,
        );
      }
      if (url === '/frames/1') {
        return jsonResponse(
          frameDetail({
            id: 1,
            filename: 'frame00000001.jpg',
            raw_filename: 'frame00000001_raw.jpg',
            detections: [
              {
                label: 'person',
                class_id: 0,
                score: 0.912,
                box: { x: 10, y: 20, width: 30, height: 40 },
                normalized_box: { xmin: 0.1, ymin: 0.2, xmax: 0.3, ymax: 0.4 },
              },
            ],
          }),
        );
      }
      if (url === '/frames/2') {
        return jsonResponse(
          frameDetail({
            id: 2,
            filename: 'frame00000002.jpg',
            detections: [
              {
                label: 'car',
                class_id: 2,
                score: 0.815,
                box: { x: 100, y: 80, width: 120, height: 60 },
                normalized_box: { xmin: 0.2, ymin: 0.1, xmax: 0.5, ymax: 0.4 },
              },
            ],
          }),
        );
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    await flushPromises();
    expect(screen.getByText('frame00000001.jpg')).toBeTruthy();
    expect(screen.getByText(/Newest saved detection frame — not live video\./)).toBeTruthy();
    expect(calls).toContain('/frames/1');
    const detailsTable = screen.getByRole('table');
    expect(within(detailsTable).getByText('person')).toBeTruthy();
    expect(within(detailsTable).getByText('class 0')).toBeTruthy();
    expect(within(detailsTable).getByText('0.912')).toBeTruthy();
    expect(within(detailsTable).getByText('[10, 20, 30, 40]')).toBeTruthy();
    expect(within(detailsTable).getByText('[0.100, 0.200, 0.300, 0.400]')).toBeTruthy();
    expect(screen.getByText('frame00000001_raw.jpg')).toBeTruthy();
    expect(screen.queryByRole('img', { name: 'Detection boxes overlay' })).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '2s' }));
    await flushPromises(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(latestCalls).toBe(2);
    expect(resolvePending).not.toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(latestCalls).toBe(2);

    await act(async () => {
      resolvePending?.(jsonResponse(framePage([second], { limit: 1 })));
      for (let index = 0; index < 8; index += 1) {
        await Promise.resolve();
      }
    });
    await flushPromises();
    expect(screen.getByText('frame00000002.jpg')).toBeTruthy();
    expect(calls).toContain('/frames/2');
    const detailsTable2 = screen.getByRole('table');
    expect(within(detailsTable2).getByText('car')).toBeTruthy();
    expect(within(detailsTable2).queryByText('person')).toBeNull();
    expect(screen.queryByRole('img', { name: 'Detection boxes overlay' })).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
      for (let index = 0; index < 8; index += 1) {
        await Promise.resolve();
      }
    });
    expect(latestCalls).toBe(3);
    expect(screen.getByText(/Refresh failed — showing last good frame\./)).toBeTruthy();
    expect(screen.getByText('frame00000002.jpg')).toBeTruthy();
    expect(within(screen.getByRole('table')).getByText('car')).toBeTruthy();

    Object.defineProperty(document, 'hidden', { configurable: true, value: true });
    document.dispatchEvent(new Event('visibilitychange'));
    await flushPromises(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000);
    });
    expect(latestCalls).toBe(3);
    expect(screen.getByText(/Auto-refresh paused while the tab is hidden/)).toBeTruthy();
    expect(screen.getByText('Paused while tab is hidden')).toBeTruthy();
  });

  it('updates latest filter state in the URL and handles empty and image-unavailable states', async () => {
    resetLocation('/#/latest');
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url.startsWith('/frames?')) {
        return jsonResponse(framePage([]));
      }
      return baseHandler()(url, init);
    });
    const empty = render(<App />);
    expect(await screen.findByText('No saved frames match these filters')).toBeTruthy();
    expect(screen.getByText('Off').getAttribute('aria-pressed')).toBe('true');
    fireEvent.change(screen.getByLabelText('Camera'), { target: { value: 'cam0' } });
    await waitFor(() => {
      expect(window.location.hash).toBe('#/latest?camera=cam0');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?camera=cam0&limit=1');
    });
    fireEvent.change(screen.getByLabelText('Label'), { target: { value: 'person' } });
    await waitFor(() => {
      expect(window.location.hash).toBe('#/latest?camera=cam0&label=person');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?camera=cam0&label=person&limit=1');
    });
    empty.unmount();

    resetLocation('/#/latest');
    installFetch((url, init) => {
      if (url === '/frames?limit=1') {
        return jsonResponse(framePage([frameSummary({ id: 3 })], { limit: 1 }));
      }
      if (url === '/frames/3') {
        return jsonResponse(
          { error: { code: 'internal_error', message: 'detail failed' } },
          500,
        );
      }
      return baseHandler()(url, init);
    });
    const unavailable = render(<App />);
    await flushPromises();
    expect(screen.getByText(/Detected objects unavailable: detail failed/)).toBeTruthy();
    expect(screen.queryByRole('img', { name: 'Detection boxes overlay' })).toBeNull();
    expect(screen.getByText('frame00000001.jpg')).toBeTruthy();
    const latestImage = screen.getByAltText('Newest saved frame 3 from cam0');
    fireEvent.error(latestImage);
    await flushPromises(2);
    expect(screen.getByText('Image unavailable')).toBeTruthy();
    expect(screen.getByText(/Snapshot metadata remains available\./)).toBeTruthy();
    expect(screen.queryByRole('img', { name: 'Detection boxes overlay' })).toBeNull();
    unavailable.unmount();
  });

  it('renders frame detail safely, toggles raw and overlays, navigates by keyboard, and shows unavailable images', async () => {
    resetLocation('/#/frames');
    const resultFrames = [
      frameSummary({ id: 1, filename: 'frame00000001.jpg' }),
      frameSummary({ id: 2, filename: 'frame00000002.jpg' }),
    ];
    const maliciousLabel = '<img src=x onerror=alert(1)>person';
    installFetch((url, init) => {
      if (url === '/frames/1') {
        return jsonResponse(
          frameDetail({
            filename: 'frame<script>evil()</script>.jpg',
            raw_filename: 'frame00000001_raw.jpg',
            detections: [
              {
                label: maliciousLabel,
                class_id: 7,
                score: 0.923,
                box: { x: 10, y: 20, width: 30, height: 40 },
                normalized_box: { xmin: 0.1, ymin: 0.2, xmax: 0.3, ymax: 0.4 },
              },
              {
                label: 'person',
                class_id: 0,
                score: 0.91,
                box: { x: 365, y: 97, width: 83, height: 166 },
                normalized_box: { xmin: 0.57, ymin: 0.27, xmax: 0.7, ymax: 0.73 },
              },
            ],
          }),
        );
      }
      return baseHandler()(url, init);
    });

    const onNavigate = vi.fn();
    const { container } = render(
      <FrameDetailView
        id={1}
        resultFrames={resultFrames}
        backHash="#/frames?camera=cam0"
        onNavigate={onNavigate}
      />,
    );

    expect(await screen.findByText(maliciousLabel)).toBeTruthy();
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('img[src="x"]')).toBeNull();
    expect(
      screen.getByRole('heading', { name: 'frame<script>evil()</script>.jpg' }),
    ).toBeTruthy();
    expect(screen.getAllByText('frame<script>evil()</script>.jpg')).toHaveLength(2);
    expect(screen.getByRole('link', { name: /Frames/ }).getAttribute('href')).toBe(
      '#/frames?camera=cam0',
    );
    expect(screen.getByText('Frame ID')).toBeTruthy();
    expect(screen.getByText('1 of 2')).toBeTruthy();
    expect(screen.getByText('2 detections')).toBeTruthy();
    expect(screen.getByText('2')).toBeTruthy();
    expect(screen.getByText('0.923')).toBeTruthy();
    expect(screen.getByText('[10, 20, 30, 40]')).toBeTruthy();
    expect(screen.getByText('[0.100, 0.200, 0.300, 0.400]')).toBeTruthy();
    expect(screen.getByText('2023-11-14 22:13:20.000000000 UTC')).toBeTruthy();
    expect(screen.getByText('1700000000000000000')).toBeTruthy();
    expect(screen.getByText('frame00000001_raw.jpg')).toBeTruthy();
    expect(
      (screen.getByRole('button', { name: /Previous frame/ }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(
      (screen.getByRole('button', { name: /Next frame/ }) as HTMLButtonElement).disabled,
    ).toBe(false);

    const annotatedImage = screen.getByAltText('Annotated saved frame 1 from cam0');
    fireEvent.load(annotatedImage);
    const rawButton = await screen.findByRole('button', { name: 'Raw' });
    fireEvent.click(rawButton);
    expect(screen.getByAltText('Raw saved frame 1 from cam0')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: /Next frame/ }));
    expect(onNavigate).toHaveBeenCalledWith('#/frames/2');
    onNavigate.mockClear();

    fireEvent.click(screen.getByRole('button', { name: 'Annotated' }));
    const reloadedAnnotated = screen.getByAltText('Annotated saved frame 1 from cam0');
    fireEvent.load(reloadedAnnotated);
    expect((screen.getByLabelText('Show detection boxes') as HTMLInputElement).disabled).toBe(
      true,
    );
    expect(screen.queryByRole('img', { name: 'Detection boxes overlay' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Raw' }));
    const reloadedRaw = screen.getByAltText('Raw saved frame 1 from cam0');
    fireEvent.load(reloadedRaw);
    fireEvent.click(screen.getByLabelText('Show detection boxes'));
    const overlay = screen.getByRole('img', { name: 'Detection boxes overlay' });
    expect(overlay.querySelector('rect.detection-box')).not.toBeNull();
    expect(overlay.querySelector('.det-group.det-person .detection-box')).not.toBeNull();
    expect(overlay.querySelector('.det-group.det-other .detection-box')).not.toBeNull();
    expect(
      overlay.querySelector('.det-group.det-person .detection-chip-text')?.textContent,
    ).toBe('person 0.91');
    const personBox = overlay.querySelector('.det-group.det-person .detection-box');
    expect(Number(personBox?.getAttribute('x'))).toBeCloseTo(0.57 * 640, 4);
    fireEvent.click(screen.getByRole('button', { name: 'Annotated' }));
    expect(screen.queryByRole('img', { name: 'Detection boxes overlay' })).toBeNull();

    fireEvent.keyDown(document, { key: ']' });
    expect(onNavigate).toHaveBeenCalledWith('#/frames/2');
    onNavigate.mockClear();
    fireEvent.keyDown(document, { key: '[' });
    expect(onNavigate).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Raw' }));
    fireEvent.error(screen.getByAltText('Raw saved frame 1 from cam0'));
    expect(screen.getByText('Image unavailable')).toBeTruthy();
    expect(screen.getByText(/SQLite metadata and detection boxes remain intact\./)).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Annotated' })).toBeTruthy();
  });

  it('disables raw with a note when missing, shows empty detections and unavailable images, and supports [ / ] navigation', async () => {
    resetLocation('/#/frames');
    const resultFrames = [
      frameSummary({ id: 1 }),
      frameSummary({ id: 2 }),
      frameSummary({ id: 3 }),
    ];
    installFetch((url, init) => {
      if (url === '/frames/2') {
        return jsonResponse(
          frameDetail({
            id: 2,
            filename: 'frame00000002.jpg',
            raw_filename: null,
            detections: [],
          }),
        );
      }
      return baseHandler()(url, init);
    });
    const onNavigate = vi.fn();
    render(
      <FrameDetailView
        id={2}
        resultFrames={resultFrames}
        backHash="#/frames"
        onNavigate={onNavigate}
      />,
    );
    await flushPromises();
    expect(screen.getByText('2 of 3')).toBeTruthy();
    const rawButton = screen.getByRole('button', { name: 'Raw' }) as HTMLButtonElement;
    expect(rawButton.disabled).toBe(true);
    expect(screen.getByText('No raw image for this frame')).toBeTruthy();
    expect(screen.getByText('No decoded detections were stored for this frame.')).toBeTruthy();
    expect((screen.getByLabelText('Show detection boxes') as HTMLInputElement).disabled).toBe(
      true,
    );

    fireEvent.keyDown(document, { key: '[' });
    expect(onNavigate).toHaveBeenCalledWith('#/frames/1');
    onNavigate.mockClear();
    fireEvent.keyDown(document, { key: ']' });
    expect(onNavigate).toHaveBeenCalledWith('#/frames/3');

    const image = screen.getByAltText('Annotated saved frame 2 from cam0');
    fireEvent.error(image);
    expect(screen.getByText('Image unavailable')).toBeTruthy();
    expect(screen.getByText(/SQLite metadata and detection boxes remain intact\./)).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Raw' })).toBeTruthy();
  });
  it('supports oldest-first sorting, honest totals, and detail links carrying result-set context', async () => {
    resetLocation('/#/frames');
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url.startsWith('/frames?')) {
        return jsonResponse(
          framePage([frameSummary({ id: 5, filename: 'frame00000005.jpg' })], {
            total: 12,
          }),
        );
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText('frame00000005.jpg')).toBeTruthy();
    fireEvent.change(screen.getByLabelText('Sort'), { target: { value: 'oldest' } });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?sort=oldest');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?limit=48&sort=oldest&include_total=true');
    });
    expect(await screen.findByText('Showing 1 of 12 matching frames')).toBeTruthy();
    expect(
      screen.getByText('Saved detection frames from the SQLite index, oldest first.'),
    ).toBeTruthy();
    expect(
      screen.getByRole('link', { name: 'Open frame 5 from cam0' }).getAttribute('href'),
    ).toBe('#/frames/5?sort=oldest');
  });

  it('reconstructs frame-detail previous/next context from filter state on a deep link', async () => {
    resetLocation('/#/frames/7?camera=cam0&label=person&limit=10&sort=oldest');
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url === '/frames/7') {
        return jsonResponse(
          frameDetail({ id: 7, filename: 'frame00000007.jpg' }),
        );
      }
      if (url === '/frames/7/neighbors?camera=cam0&label=person&sort=oldest') {
        return jsonResponse({
          id: 7,
          in_result: true,
          position: 2,
          total: 5,
          previous: frameSummary({ id: 6, filename: 'frame00000006.jpg', camera_id: 'cam0' }),
          next: frameSummary({ id: 8, filename: 'frame00000008.jpg', camera_id: 'cam0' }),
        });
      }
      if (url === '/frames/8') {
        return jsonResponse(
          frameDetail({ id: 8, filename: 'frame00000008.jpg' }),
        );
      }
      if (url === '/frames/8/neighbors?camera=cam0&label=person&sort=oldest') {
        return jsonResponse({
          id: 8,
          in_result: true,
          position: 3,
          total: 5,
          previous: frameSummary({ id: 7, filename: 'frame00000007.jpg', camera_id: 'cam0' }),
          next: frameSummary({ id: 9, filename: 'frame00000009.jpg', camera_id: 'cam0' }),
        });
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText('2 of 5')).toBeTruthy();
    expect(calls).toContain('/frames/7/neighbors?camera=cam0&label=person&sort=oldest');
    const backLink = screen
      .getAllByRole('link', { name: /Frames/ })
      .find((link) => link.getAttribute('href')?.includes('camera=cam0'));
    expect(backLink?.getAttribute('href')).toBe(
      '#/frames?camera=cam0&label=person&limit=10&sort=oldest',
    );
    expect(
      (screen.getByRole('button', { name: /Previous frame/ }) as HTMLButtonElement).disabled,
    ).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: /Next frame/ }));
    await waitFor(() => {
      expect(window.location.hash).toBe(
        '#/frames/8?camera=cam0&label=person&limit=10&sort=oldest',
      );
    });
    expect(await screen.findByText('3 of 5')).toBeTruthy();
    expect(calls).toContain('/frames/8/neighbors?camera=cam0&label=person&sort=oldest');
  });

  it('shows not-in-result context and retries failed result-set reconstruction', async () => {
    resetLocation('/#/frames');
    const context = {
      filters: {
        camera: 'cam0',
        label: '',
        fromUnixNs: '',
        toUnixNs: '',
        limit: 48,
        sort: 'newest' as const,
      },
      cursor: null,
    };
    let attempts = 0;
    installFetch((url, init) => {
      if (url === '/frames/7') {
        return jsonResponse(frameDetail({ id: 7 }));
      }
      if (url === '/frames/7/neighbors?camera=cam0') {
        attempts += 1;
        if (attempts === 1) {
          return jsonResponse(
            { error: { code: 'internal_error', message: 'context failed' } },
            500,
          );
        }
        return jsonResponse({
          id: 7,
          in_result: false,
          position: null,
          total: 3,
          previous: null,
          next: null,
        });
      }
      return baseHandler()(url, init);
    });

    const first = render(
      <FrameDetailView
        id={7}
        resultFrames={[]}
        backHash="#/frames?camera=cam0"
        context={context}
        onNavigate={vi.fn()}
      />,
    );
    expect(
      await screen.findByText(/Result-set context unavailable: context failed/),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Retry context' }));
    expect(
      await screen.findByText('Not in the filtered result set (3 matching)'),
    ).toBeTruthy();
    expect(
      (first.getByRole('button', { name: /Previous frame/ }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(
      (first.getByRole('button', { name: /Next frame/ }) as HTMLButtonElement).disabled,
    ).toBe(true);
    first.unmount();
  });

  it('shows the effective configuration read-only and retries a failed request', async () => {
    resetLocation('/#/config');
    let attempts = 0;
    installFetch((url, init) => {
      if (url === '/config') {
        attempts += 1;
        if (attempts === 1) {
          return jsonResponse(
            { error: { code: 'internal_error', message: 'configuration unavailable' } },
            500,
          );
        }
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText('Could not load configuration')).toBeTruthy();
    expect(screen.getByText('configuration unavailable')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));

    expect(
      await screen.findByText(
        'Effective startup configuration — read-only. Edit the TOML file and restart Pharus to change options.',
      ),
    ).toBeTruthy();
    expect(screen.getByRole('heading', { name: 'Configuration' })).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Config' }).getAttribute('aria-current')).toBe(
      'page',
    );
    expect(screen.getByText('GET /config')).toBeTruthy();

    const detector = screen.getByRole('region', { name: 'Detector' });
    expect(within(detector).getByText('edgetpu')).toBeTruthy();
    expect(within(detector).getByText('yolov5')).toBeTruthy();
    expect(within(detector).getAllByText('not set').length).toBeGreaterThan(0);
    const output = screen.getByRole('region', { name: 'Output' });
    expect(within(output).getByText('person, car')).toBeTruthy();
    expect(within(output).getByText('/tmp/pharus-demo/detections')).toBeTruthy();
    const api = screen.getByRole('region', { name: 'API and UI' });
    expect(within(api).getByText('127.0.0.1:8080')).toBeTruthy();
    const cameras = screen.getByRole('region', { name: 'Cameras' });
    expect(within(cameras).getByText('crowded')).toBeTruthy();
    expect(within(cameras).getByText('rtsp://127.0.0.1:8555/pedestrians')).toBeTruthy();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(screen.queryByRole('combobox')).toBeNull();
  });

});
