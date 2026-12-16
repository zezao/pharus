export const DEFAULT_LIMIT = 48;
export const PAGE_SIZE_OPTIONS = [12, 24, 48, 96, 192];

export type FrameSort = 'newest' | 'oldest';

export interface FrameFilters {
  camera: string;
  label: string;
  fromUnixNs: string;
  toUnixNs: string;
  limit: number;
  sort: FrameSort;
}

export const EMPTY_FILTERS: FrameFilters = {
  camera: '',
  label: '',
  fromUnixNs: '',
  toUnixNs: '',
  limit: DEFAULT_LIMIT,
  sort: 'newest',
};

export interface FramesRouteState {
  filters: FrameFilters;
  cursor: string | null;
}

export interface LatestFilters {
  camera: string;
  label: string;
}

export interface LatestRouteState {
  filters: LatestFilters;
}

export type Route =
  | { name: 'frames'; state: FramesRouteState }
  | { name: 'frame-detail'; id: number; state: FramesRouteState }
  | { name: 'latest'; state: LatestRouteState }
  | { name: 'config' }
  | { name: 'not-found'; path: string };

function normalizeNsParam(value: string | null): string {
  if (!value || !/^\d+$/.test(value)) {
    return '';
  }
  return value;
}

function parseLimit(value: string | null): number {
  if (!value || !/^\d+$/.test(value)) {
    return DEFAULT_LIMIT;
  }
  const limit = Number(value);
  if (!Number.isSafeInteger(limit) || limit < 1) {
    return DEFAULT_LIMIT;
  }
  return limit;
}

function parseSort(value: string | null): FrameSort {
  return value === 'oldest' ? 'oldest' : 'newest';
}

export function parseFramesParams(params: URLSearchParams): FramesRouteState {
  return {
    filters: {
      camera: params.get('camera') ?? '',
      label: params.get('label') ?? '',
      fromUnixNs: normalizeNsParam(params.get('from_unix_ns')),
      toUnixNs: normalizeNsParam(params.get('to_unix_ns')),
      limit: parseLimit(params.get('limit')),
      sort: parseSort(params.get('sort')),
    },
    cursor: params.get('cursor') || null,
  };
}

export function parseLatestParams(params: URLSearchParams): LatestRouteState {
  return {
    filters: {
      camera: params.get('camera') ?? '',
      label: params.get('label') ?? '',
    },
  };
}

function splitHash(hash: string): { path: string; params: URLSearchParams } {
  const raw = hash.startsWith('#') ? hash.slice(1) : hash;
  const queryIndex = raw.indexOf('?');
  const path = queryIndex === -1 ? raw : raw.slice(0, queryIndex);
  const query = queryIndex === -1 ? '' : raw.slice(queryIndex + 1);
  return { path: path || '/', params: new URLSearchParams(query) };
}

export function parseHash(hash: string): Route {
  const { path, params } = splitHash(hash);
  if (path === '/' || path === '/frames') {
    return { name: 'frames', state: parseFramesParams(params) };
  }
  if (path === '/latest') {
    return { name: 'latest', state: parseLatestParams(params) };
  }
  if (path === '/config') {
    return { name: 'config' };
  }
  const detail = /^\/frames\/(\d+)$/.exec(path);
  if (detail) {
    const id = Number(detail[1]);
    if (Number.isSafeInteger(id) && id > 0) {
      return { name: 'frame-detail', id, state: parseFramesParams(params) };
    }
  }
  return { name: 'not-found', path };
}

function appendFramesParams(params: URLSearchParams, state: FramesRouteState): void {
  const { filters, cursor } = state;
  if (filters.camera) params.set('camera', filters.camera);
  if (filters.label) params.set('label', filters.label);
  if (filters.fromUnixNs) params.set('from_unix_ns', filters.fromUnixNs);
  if (filters.toUnixNs) params.set('to_unix_ns', filters.toUnixNs);
  if (filters.limit !== DEFAULT_LIMIT) params.set('limit', String(filters.limit));
  if (filters.sort !== 'newest') params.set('sort', filters.sort);
  if (cursor) params.set('cursor', cursor);
}

export function buildFramesHash(state: FramesRouteState): string {
  const params = new URLSearchParams();
  appendFramesParams(params, state);
  const query = params.toString();
  return query ? `#/frames?${query}` : '#/frames';
}

export function buildLatestHash(filters: LatestFilters): string {
  const params = new URLSearchParams();
  if (filters.camera) params.set('camera', filters.camera);
  if (filters.label) params.set('label', filters.label);
  const query = params.toString();
  return query ? `#/latest?${query}` : '#/latest';
}

export function buildFrameDetailHash(id: number, state?: FramesRouteState): string {
  if (!state) {
    return `#/frames/${id}`;
  }
  const params = new URLSearchParams();
  appendFramesParams(params, state);
  const query = params.toString();
  return query ? `#/frames/${id}?${query}` : `#/frames/${id}`;
}

export function replaceHash(hash: string): void {
  const normalized = hash.startsWith('#') ? hash : `#${hash}`;
  window.history.replaceState(
    null,
    '',
    `${window.location.pathname}${window.location.search}${normalized}`,
  );
}
