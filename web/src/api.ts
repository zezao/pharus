import type {
  CamerasResponse,
  ConfigResponse,
  FrameDetail,
  FrameList,
  FrameNeighbors,
  Health,
  LabelsResponse,
} from './types';
import type { FrameFilters as Filters, LatestFilters } from './url';

export class ApiError extends Error {
  status: number;
  code: string | null;

  constructor(message: string, status = 0, code: string | null = null) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
  }
}

async function fetchJson<T>(path: string, signal?: AbortSignal): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, {
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      signal,
    });
  } catch (error) {
    if (signal?.aborted) {
      throw error;
    }
    throw new ApiError('Cannot reach the Pharus API');
  }
  if (!response.ok) {
    let code: string | null = null;
    let message = `API request failed with status ${response.status}`;
    try {
      const body = (await response.json()) as {
        error?: { code?: unknown; message?: unknown };
      };
      if (typeof body?.error?.code === 'string') {
        code = body.error.code;
      }
      if (typeof body?.error?.message === 'string' && body.error.message) {
        message = body.error.message;
      }
    } catch {
      // Keep the fallback status message when the error body is not JSON.
    }
    throw new ApiError(message, response.status, code);
  }
  try {
    return (await response.json()) as T;
  } catch {
    throw new ApiError('API returned an invalid JSON response', response.status);
  }
}

export function framesPath(filters: Filters, cursor?: string | null): string {
  const params = new URLSearchParams();
  if (filters.camera) params.set('camera', filters.camera);
  if (filters.label) params.set('label', filters.label);
  if (filters.fromUnixNs) params.set('from_unix_ns', filters.fromUnixNs);
  if (filters.toUnixNs) params.set('to_unix_ns', filters.toUnixNs);
  params.set('limit', String(filters.limit));
  if (filters.sort !== 'newest') params.set('sort', filters.sort);
  params.set('include_total', 'true');
  if (cursor) params.set('cursor', cursor);
  return `/frames?${params.toString()}`;
}

export function frameNeighborsPath(id: number, filters: Filters): string {
  const params = new URLSearchParams();
  if (filters.camera) params.set('camera', filters.camera);
  if (filters.label) params.set('label', filters.label);
  if (filters.fromUnixNs) params.set('from_unix_ns', filters.fromUnixNs);
  if (filters.toUnixNs) params.set('to_unix_ns', filters.toUnixNs);
  if (filters.sort !== 'newest') params.set('sort', filters.sort);
  const query = params.toString();
  return query ? `/frames/${id}/neighbors?${query}` : `/frames/${id}/neighbors`;
}

export function latestFramesPath(filters: LatestFilters): string {
  const params = new URLSearchParams();
  if (filters.camera) params.set('camera', filters.camera);
  if (filters.label) params.set('label', filters.label);
  params.set('limit', '1');
  return `/frames?${params.toString()}`;
}

export function fetchHealth(signal?: AbortSignal): Promise<Health> {
  return fetchJson<Health>('/health', signal);
}

export function fetchCameras(signal?: AbortSignal): Promise<CamerasResponse> {
  return fetchJson<CamerasResponse>('/cameras', signal);
}

export function fetchLabels(signal?: AbortSignal): Promise<LabelsResponse> {
  return fetchJson<LabelsResponse>('/labels', signal);
}

export function fetchConfig(signal?: AbortSignal): Promise<ConfigResponse> {
  return fetchJson<ConfigResponse>('/config', signal);
}

export function fetchFrames(
  filters: Filters,
  cursor?: string | null,
  signal?: AbortSignal,
): Promise<FrameList> {
  return fetchJson<FrameList>(framesPath(filters, cursor), signal);
}

export function fetchLatestFrame(
  filters: LatestFilters,
  signal?: AbortSignal,
): Promise<FrameList> {
  return fetchJson<FrameList>(latestFramesPath(filters), signal);
}

export function fetchFrameDetail(id: number, signal?: AbortSignal): Promise<FrameDetail> {
  return fetchJson<FrameDetail>(`/frames/${id}`, signal);
}

export function fetchFrameNeighbors(
  id: number,
  filters: Filters,
  signal?: AbortSignal,
): Promise<FrameNeighbors> {
  return fetchJson<FrameNeighbors>(frameNeighborsPath(id, filters), signal);
}

export function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message) {
    return error.message;
  }
  return 'Unexpected error';
}
