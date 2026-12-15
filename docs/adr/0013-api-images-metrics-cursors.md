# ADR 0013: API Image Serving, API Metrics, and Cursor Pagination

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0008](0008-raw-frames.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0011](0011-sqlite-index.md)
  - [ADR 0012](0012-http-query-api.md)
  - [ADR 0014](0014-web-ui.md)

## Context

The E3 read-only HTTP query API is implemented in `src/api.rs`
([ADR 0012](0012-http-query-api.md)). It serves JSON metadata from the E1
SQLite index on bounded standard-library workers and is disabled by default.
The E3 follow-ups in the ADR 0012 roadmap were:

- safe saved-frame image serving for the future E4 web UI;
- API request/lifecycle metrics exposed through the existing B4 Prometheus
  endpoint;
- opaque keyset cursor pagination for `GET /frames` in addition to bounded
  offset paging.

These follow-ups must keep the media pipelines, camera supervision, event
semantics, and E1 index writer unchanged. API work still runs on isolated,
bounded workers and must never block media callbacks, supervisors, event
consumers, or index writes. New API options default off so existing configs,
files, logs, metrics, and JSON schemas remain unchanged except for documented
additive fields and series.

## Decision

### Saved-frame image serving

Add `api.serve_images`, a boolean that defaults to `false`:

```toml
[api]
enabled = true
serve_images = true    # default false; serves indexed JPEGs only
```

When `serve_images = false` the routes `GET /frames/{id}/image` and
`GET /frames/{id}/raw` return `404 not_found` before any SQLite or filesystem
work, and startup does not inspect `output.root`. When `serve_images = true`:

- `GET /frames/{id}/image` serves the indexed annotated JPEG (`frames.filename`).
- `GET /frames/{id}/raw` serves the indexed raw sibling (`frames.raw_filename`)
  and returns `404 not_found` when the row has no raw sibling.
- Both routes accept only `GET`, reject any query parameters with `400
  invalid_query`, validate the id like `GET /frames/{id}` (`400 invalid_id`),
  and keep JSON error objects for failures.
- Successful responses send `200 OK`, `Content-Type: image/jpeg`,
  `Content-Length`, and `Connection: close`. The file is copied in bounded
  64 KiB chunks with request-deadline and shutdown checks, so a large file or a
  slow client cannot consume unbounded memory or block shutdown.
- `ApiServer::start` receives the configured `output.root` and stores its
  canonical path only when `serve_images = true`. Startup fails clearly when
  the root is missing, is not a directory, or cannot be canonicalized.

Path safety resolves each path from the SQLite row rather than from the URL.
The camera ID must match the normal safe camera-ID rule, and the filename must
be a single safe path component (`..`, path separators, NULs, and control
characters are rejected) that matches the managed annotated or raw frame name
patterns (`frameNNNNNNNN.jpg`, timestamp names with optional collision suffix,
and `_raw.jpg` siblings). Sidecars, arbitrary JSON, and arbitrary JPEG files
are never served. The camera directory and file are rejected if they are
symlinks or non-regular files; canonicalization must place the camera directory
directly under the canonical `output.root` and the file directly under that
camera directory. Missing, pruned, stale, unsafe, symlinked, and non-regular
rows return a clear JSON `404 not_found` error.

### API metrics in the existing Prometheus endpoint

API metrics are recorded in an atomic, fixed-cardinality `ApiMetrics` handle
owned by `MetricsStore` and shared with `ApiServer::start_with_metrics`. The
handle exists even when `metrics.enabled = false`, so request accounting works
internally while only the existing `GET /metrics` listener exposes it. The
default metrics behavior (no socket unless enabled) is unchanged. Snapshotting
copies atomic values and formatting happens outside any locks; network writes
never hold metrics locks.

The formatter appends these additive series after the existing B4 output
without changing existing metric names, labels, semantics, or ordering:

- `pharus_api_requests_total{route="...",status="..."}` counter with fixed
  route labels `health`, `frames`, `frame_detail`, `frame_image`, `frame_raw`,
  and `unknown`, and fixed status labels `200`, `400`, `404`, `405`, `408`,
  `431`, and `500`. Raw paths and query values never appear in labels.
- `pharus_api_active_connections` gauge for connections currently assigned to a
  worker.
- `pharus_api_connection_rejections_total{reason="connection_limit"|"spawn"}`
  counter for accepted connections rejected by the concurrency bound or a
  failed worker spawn. Rejected connections do not increment request counters.
- `pharus_api_query_errors_total` counter for `invalid_query` and `invalid_id`
  responses.
- `pharus_api_internal_errors_total` counter for `internal_error` responses.
- `pharus_api_query_duration_seconds_sum` and
  `pharus_api_query_duration_seconds_count` summary of request processing time
  after a request line is recognized.

Every completed HTTP response is recorded exactly once with its route and
status, including image responses, malformed requests, timeouts, oversized
headers, and internal SQLite errors. Requests that fail before a route is
recognized use `route="unknown"`; ones whose request line is already buffered
timeouts or oversized-header replies still use the parsed route.

### Cursor pagination

`GET /frames` adds an optional `cursor` query parameter. It is mutually
exclusive with `offset`: supplying both, an empty cursor, a malformed or
unsupported cursor, or a cursor longer than `MAX_API_CURSOR_BYTES` (1024)
returns `400 invalid_query`. Offset behavior remains unchanged, including
`MAX_API_OFFSET = 1_000_000`, `limit` bounds, and `has_more` computed with a
`limit + 1` fetch.

Cursors are opaque values with an explicit version prefix:

```text
v1.<base64url-without-padding>
```

The base64url payload (URL-safe alphabet `A-Za-z0-9-_`, no `=` padding) encodes
a one-byte version (`1`), the last returned row's `timestamp_unix_ns` as
eight big-endian bytes, and length-prefixed UTF-8 `camera_id` and `filename`.
The payload contains only the keyset position for the deterministic order
`timestamp_unix_ns DESC, camera_id ASC, filename ASC` (the `(camera_id,
filename)` unique constraint makes this total). Clients must treat it as
opaque and must not construct or depend on its internals.

The next page applies a strict keyset predicate:

```sql
timestamp_unix_ns < :cursor_ts
OR (timestamp_unix_ns = :cursor_ts AND camera_id > :cursor_camera)
OR (timestamp_unix_ns = :cursor_ts AND camera_id = :cursor_camera
    AND filename > :cursor_filename)
```

combined with the same camera/label/time filters. Because pagination does not
look up the cursor row, the cursor still works if that row was pruned. Ties
across timestamp, camera, or filename boundaries neither duplicate nor skip
rows. Clients must reuse the same filter values and ordering for every page of
a traversal; changing filters mid-traversal is unsupported and can produce
inconsistent pages because the cursor encodes only a position, not filter
state. The response keeps `frames`, `limit`, `offset`, `count`, and `has_more`
and adds a nullable `next_cursor`: it is a string when `has_more` is true and
`null` otherwise. Cursor requests report `offset = 0`.

## Consequences

Positive:

- The future E4 UI can fetch indexed photographs and raw siblings without
  directory scans, with strict route, method, query, path, and symlink checks.
- Image responses stream with fixed memory and the same request timeout and
  shutdown guarantees as JSON requests.
- API traffic is observable through the existing Prometheus endpoint with
  bounded labels and no new dependency, async runtime, or metrics lock during
  network writes.
- Keyset pagination gives stable traversal under ties and pruning without
  total-count queries; offset paging remains compatible.
- All new behavior defaults off or additive and leaves existing media/index
  paths untouched.

Negative:

- `serve_images = true` broadens the API's exposure from index metadata to
  image bytes. There is still no TLS, authentication, authorization, CORS,
  keep-alive, or compression; keep the loopback default or front it with a
  trusted authenticated proxy. Filesystem permissions and the output root are
  part of the security boundary.
- Image serving reads only files still present on disk, so rows whose files were
  pruned or removed return `404`; [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md)
  adds single byte-range responses (`206`/`416`/`400 invalid_range`), while
  generated thumbnails and cache headers remain deferred.
- Cursor semantics depend on the reused filters and ordering. [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md)
  adds configurable `newest`/`oldest` sorting with a `v2.` cursor for oldest
  and opt-in filtered totals (`include_total=true`); there is still no cursor
  for `/frames/{id}`.
- API metrics are in-memory and reset on daemon restart; all fixed request
  route/status combinations are emitted even when zero (54 after
  [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md) adds `206`/`416`).
- Each request still opens a fresh read-only SQLite connection; no HTTP
  connection reuse or pooling is added.

## Alternatives Considered

### Serving files by URL-encoded filename or a static file server

Rejected: serving `<root>/<camera>/<filename>` directly from the request path
would broaden traversal/symlink/sidecar risk and bypass index authorization.
Resolving the managed filename from the SQLite row and validating/canonicalizing
it under `output.root` keeps the index as the only lookup key.

### Range requests, thumbnails, or an image cache

Deferred: the E4 UI can request full JPEGs through the bounded streaming route
first. Thumbnails would add derived files and invalidation/pruning rules that
belong with a UI-specific design later.

### Using an external HTTP crate or async runtime

Rejected for the same reason as ADR 0012: dependency-free `std::net` workers
cover the small read-only route set without introducing async into the daemon
or changing camera threads.

### Per-request path labels or raw query values in metrics

Rejected: arbitrary paths and query strings would make Prometheus cardinality
unbounded. Fixed route and status labels plus separate fixed error/rejection
counters keep the series bounded.

### Updating metrics under a mutex while writing responses

Rejected: atomic counters and a snapshot copied before formatting keep updates
non-blocking and keep network writes away from shared locks.

### Offset pagination plus a `next_offset` token only

Rejected: offset paging can skip or duplicate rows when frames are pruned or
inserted between pages. Keyset cursors use the indexed ordering directly and
remain valid after the cursor row is pruned.

## Follow-up

- Done in [ADR 0014](0014-web-ui.md): the embedded read-only web UI at `/ui`
  and `/cameras`/`/labels` helper endpoints, preserving the existing fixed API
  metric route/status series.
- Covered by tests: `serve_images` config defaults/validation and example
  config parsing; annotated/raw image success, headers, missing raw, missing,
  pruned and stale ids, unsafe/traversal/symlink/sidecar/non-regular rejection,
  disabled routes, GET/query/id strictness, unusable output root startup,
  slow-client timeout/shutdown; Prometheus API series/labels/counters/summary
  and existing B4 compatibility, disabled-metrics internal accounting,
  connection-limit/spawn rejection and request error/status accounting; cursor
  keyset filtering/ordering/ties/traversal, malformed/conflicting/oversized
  cursors, bounds and offset compatibility; and an end-to-end CPU daemon test
  indexing raw frames, serving images, paginating cursors, and exposing API
  counters through `/metrics`.
- [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md) adds single byte
  range support, `sort=newest|oldest`, opt-in `include_total=true` filtered
  totals, and additive `206`/`416` API metric status labels; see also the
  deployment guide for the trusted TLS/auth reverse-proxy boundary.
- Remaining limitations: no built-in TLS/auth, keep-alive, CORS, compression,
  generated thumbnails, or connection pooling; API metrics and counters reset
  on process restart.
- Built-in TLS/auth and rate limiting remain deliberate operator/proxy work
  ([`docs/deployment.md`](../deployment.md)) rather than widening this API.
