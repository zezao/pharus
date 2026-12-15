import { describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { App } from './app';
import { FrameDetailView } from './frame-detail';
import type { FrameDetail, FrameList, FrameSummary } from './types';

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
  options: { hasMore?: boolean; nextCursor?: string | null; limit?: number } = {},
): FrameList {
  return {
    frames,
    limit: options.limit ?? 50,
    offset: 0,
    count: frames.length,
    has_more: options.hasMore ?? false,
    next_cursor: options.nextCursor ?? null,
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

function baseHandler(overrides: Partial<Record<string, () => Response | Promise<Response>>> = {}): FetchHandler {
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
    return jsonResponse({ error: { code: 'not_found', message: 'route not found' } }, 404);
  };
}

describe('Pharus web UI', () => {
  it('renders health, loads frames, and updates filter state in the URL', async () => {
    window.history.replaceState(null, '', '/#/frames');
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
          ]),
        );
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText(/Version 1\.2\.3/)).toBeTruthy();
    expect(screen.getByText('Frames 9')).toBeTruthy();
    expect(screen.getByText('Detections 14')).toBeTruthy();
    expect(await screen.findByText('frame00000005.jpg')).toBeTruthy();
    expect(screen.getByText('Raw available')).toBeTruthy();
    expect(await screen.findByRole('option', { name: 'cam0' })).toBeTruthy();

    fireEvent.change(screen.getByLabelText('Camera'), { target: { value: 'cam0' } });
    fireEvent.change(screen.getByLabelText('Label'), { target: { value: 'person' } });
    fireEvent.change(screen.getByLabelText('Page size'), { target: { value: '10' } });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?camera=cam0&label=person&limit=10');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?camera=cam0&label=person&limit=10');
    });

    fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames');
    });
    await waitFor(() => {
      expect(calls).toContain('/frames?limit=50');
    });
  });

  it('applies custom UTC ranges and validates reversed ranges', async () => {
    window.history.replaceState(null, '', '/#/frames');
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        return jsonResponse(framePage([]));
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    fireEvent.change(await screen.findByLabelText('UTC time range'), { target: { value: 'custom' } });
    fireEvent.input(screen.getByLabelText('From (UTC)'), {
      target: { value: '2023-11-14T22:00:00' },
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
  });

  it('drives cursor pagination with next_cursor and preserves cursor state in the URL', async () => {
    window.history.replaceState(null, '', '/#/frames?camera=cam0&limit=2');
    const calls: string[] = [];
    installFetch((url, init) => {
      calls.push(url);
      if (url.includes('cursor=v1.next')) {
        return jsonResponse(
          framePage([frameSummary({ id: 4, filename: 'frame00000004.jpg', camera_id: 'cam0' })], {
            limit: 2,
          }),
        );
      }
      if (url.startsWith('/frames?')) {
        return jsonResponse(
          framePage([frameSummary({ id: 5, filename: 'frame00000005.jpg', camera_id: 'cam0' })], {
            hasMore: true,
            nextCursor: 'v1.next',
            limit: 2,
          }),
        );
      }
      return baseHandler()(url, init);
    });

    render(<App />);
    expect(await screen.findByText('frame00000005.jpg')).toBeTruthy();
    expect(calls).toContain('/frames?camera=cam0&limit=2');
    expect(screen.queryByText(/page 2/i)).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
    expect(await screen.findByText('frame00000004.jpg')).toBeTruthy();
    expect(screen.getByText('frame00000005.jpg')).toBeTruthy();
    await waitFor(() => {
      expect(window.location.hash).toContain('cursor=v1.next');
    });
    expect(calls).toContain('/frames?camera=cam0&limit=2&cursor=v1.next');
    expect(screen.getByText('End of results')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Back to newest page' }));
    await waitFor(() => {
      expect(window.location.hash).toBe('#/frames?camera=cam0&limit=2');
    });
  });

  it('shows frame errors with retry and an empty state', async () => {
    window.history.replaceState(null, '', '/#/frames');
    let attempts = 0;
    installFetch((url, init) => {
      if (url.startsWith('/frames?')) {
        attempts += 1;
        if (attempts === 1) {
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
    expect(await screen.findByText('Could not load frames')).toBeTruthy();
    expect(screen.getByText('index is unavailable')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('No saved frames found')).toBeTruthy();
  });

  it('auto-refreshes the latest saved frame without overlap, pauses hidden, and keeps the last good frame', async () => {
    vi.useFakeTimers();
    window.history.replaceState(null, '', '/#/latest');
    const first = frameSummary({ id: 1, filename: 'frame00000001.jpg' });
    const second = frameSummary({ id: 2, filename: 'frame00000002.jpg' });
    let latestCalls = 0;
    let resolvePending: ((response: Response) => void) | null = null;
    installFetch((url, init) => {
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
      return baseHandler()(url, init);
    });

    render(<App />);
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByText('frame00000001.jpg')).toBeTruthy();
    expect(screen.getByText(/not live video/i)).toBeTruthy();

    fireEvent.change(screen.getByLabelText('Auto-refresh'), { target: { value: '2' } });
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
      for (let index = 0; index < 6; index += 1) {
        await Promise.resolve();
      }
    });
    expect(screen.getByText('frame00000002.jpg')).toBeTruthy();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(latestCalls).toBe(3);
    expect(screen.getByText(/Refresh failed; showing the last good frame/)).toBeTruthy();
    expect(screen.getByText('frame00000002.jpg')).toBeTruthy();

    Object.defineProperty(document, 'hidden', { configurable: true, value: true });
    document.dispatchEvent(new Event('visibilitychange'));
    await act(async () => {
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(4000);
    });
    expect(latestCalls).toBe(3);
    expect(screen.getByText(/Auto-refresh paused while the tab is hidden/)).toBeTruthy();
  });

  it('renders frame detail safely, toggles raw and overlays, and navigates the result set', async () => {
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
                class_id: 0,
                score: 0.923,
                box: { x: 10, y: 20, width: 30, height: 40 },
                normalized_box: { xmin: 0.1, ymin: 0.2, xmax: 0.3, ymax: 0.4 },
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
    expect(screen.getByText('frame<script>evil()</script>.jpg')).toBeTruthy();
    expect(screen.getByText('1 of 2')).toBeTruthy();
    expect((screen.getByRole('button', { name: '← Previous' }) as HTMLButtonElement).disabled).toBe(
      true,
    );

    const annotatedImage = screen.getByAltText('Annotated saved frame 1 from cam0');
    fireEvent.load(annotatedImage);
    const rawButton = await screen.findByRole('button', { name: 'Raw' });
    fireEvent.click(rawButton);
    expect(screen.getByAltText('Raw saved frame 1 from cam0')).toBeTruthy();
    expect(
      (screen.getByRole('button', { name: 'Next →' }) as HTMLButtonElement).disabled,
    ).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Next →' }));
    expect(onNavigate).toHaveBeenCalledWith('#/frames/2');

    fireEvent.click(screen.getByRole('button', { name: 'Annotated' }));
    const reloadedAnnotated = screen.getByAltText('Annotated saved frame 1 from cam0');
    fireEvent.load(reloadedAnnotated);
    fireEvent.click(screen.getByLabelText('Show detection boxes'));
    expect(screen.getByRole('img', { name: 'Detection boxes overlay' })).toBeTruthy();
    expect(container.querySelector('rect.detection-box')).not.toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Raw' }));
    fireEvent.error(screen.getByAltText('Raw saved frame 1 from cam0'));
    expect(screen.getByText('Image unavailable')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Annotated' })).toBeTruthy();
  });

  it('hides the raw toggle and shows a placeholder when annotated images are unavailable', async () => {
    installFetch((url, init) => {
      if (url === '/frames/2') {
        return jsonResponse(
          frameDetail({
            id: 2,
            raw_filename: 'frame00000002_raw.jpg',
          }),
        );
      }
      return baseHandler()(url, init);
    });
    render(
      <FrameDetailView
        id={2}
        resultFrames={[]}
        backHash="#/frames"
        onNavigate={vi.fn()}
      />,
    );
    const image = await screen.findByAltText('Annotated saved frame 2 from cam0');
    fireEvent.error(image);
    expect(screen.getByText('Image unavailable')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Raw' })).toBeNull();
  });
});
