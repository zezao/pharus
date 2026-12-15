# ADR 0012: Read-Only HTTP Query API over the SQLite Index

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0003](0003-thin-rust-supervisor.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0006](0006-structured-detection-metadata.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0011](0011-sqlite-index.md)
  - [ADR 0013](0013-api-images-metrics-cursors.md)
  - [ADR 0014](0014-web-ui.md)

## Context

Roadmap item E3 asks for an HTTP API over the SQLite index added in E1. The
index already stores persisted frames and decoded detections in a WAL database
on a dedicated bounded writer thread ([ADR 0011](0011-sqlite-index.md)). The
daemon has no async runtime; each camera is supervised by one standard-library
thread ([ADR 0001](0001-one-pipeline-per-camera.md), [ADR 0003](0003-thin-rust-supervisor.md)),
and the Prometheus endpoint already uses a small dependency-free `std::net`
listener ([ADR 0010](0010-events-and-metrics.md)).

The API is an optional, read-only application-layer consumer of the index. It
must not change media pipelines, detector decoding, camera supervision, saved
names, sidecars, filters, raw pairing, cooldowns, caps, retention, B2 stats,
B3 events, B4 metrics, or E1 index writes. Slow HTTP clients, malformed
requests, and SQLite read contention must never block camera supervisors,
event consumers, or index writes. The API is disabled by default and must fail
clearly on explicit setup errors.

## Decision

### Configuration and defaults

Add an `[api]` table:

```toml
[api]
enabled = false                 # optional read-only HTTP query API; default false
bind = "127.0.0.1:8080"         # loopback IP:PORT by default
max_connections = 16            # bounded concurrent HTTP connections/workers
request_timeout_ms = 2000       # request/response deadline and socket timeout
default_limit = 50              # default page size for GET /frames
max_limit = 200                 # maximum accepted page size
```

Rules:

- `api.enabled` defaults to `false`; when disabled, no socket is bound, no API
  thread is started, and no API state or file is created. Existing output,
  logs, stats, events, metrics, and index behavior are unchanged.
- `api.enabled = true` requires `index.enabled = true`. Enabling the API
  without the SQLite index fails config validation before GStreamer or camera
  supervisors are started, with a clear error naming both fields.
- `api.bind` must parse as an `IP:PORT` `SocketAddr` (IPv6 in brackets),
  defaulting to loopback `127.0.0.1:8080`.
- `api.max_connections` must be in `1..=256`. Excess accepted connections are
  dropped immediately without blocking the accept loop or other workers.
- `api.request_timeout_ms` must be in `1..=60000`. It bounds header reads,
  request processing deadlines, and response writes; workers also use short
  I/O timeouts so shutdown checks are prompt.
- `api.max_limit` must be in `1..=1000`, `api.default_limit` must be in
  `1..=api.max_limit`. Requests with `limit` outside `1..=max_limit` are
  rejected with a JSON error instead of silently clamping or returning
  unbounded results.
- Configuration validation runs in `Config::validate`, so invalid binds,
  limits, timeouts, or API-without-index setups fail before any listener is
  bound.

### HTTP stack and concurrency

The API is implemented in `src/api.rs` with the standard library's
`std::net::TcpListener`/`TcpStream`, matching the metrics endpoint. No HTTP
crate or async runtime is added.

- A dedicated `pharus-api` listener thread accepts non-blocking connections and
  spawns a bounded worker per active connection up to `max_connections`.
- Each worker has a `request_timeout_ms` deadline, short socket read/write
  timeouts (at most 100 ms), `TCP_NODELAY`, and a hard 8 KiB request-header
  limit. Oversized headers return `431`; malformed/incomplete requests return
  `400`; stalled reads return `408` unless shutdown is in progress.
- Only `GET` is accepted; other methods return `405 Method Not Allowed` with
  `Allow: GET`. Responses use `Connection: close`, `Content-Length`, and
  `Content-Type: application/json; charset=utf-8`.
- The listener and workers check an atomic shutdown flag. Shutdown stops the
  listener, lets workers exit within their short I/O timeout/deadline (or a
  bounded SQLite busy wait if a query is in flight), and joins them. A slow or
  malformed client occupies at most its own worker and cannot delay other
  requests, camera supervisors, or event/index threads.
- The API thread is started after `IndexService::start` has created/opened the
  database and schema, and before camera supervisors start, so explicitly
  enabled setup failures fail fast. On daemon shutdown the API server is
  stopped before the event consumer and SQLite index writer are stopped.
- `ApiServer::start` validates that the configured database can be opened
  read-only with the expected schema version before binding the listener.
  Missing, corrupt, directory, or unsupported-schema paths fail with the path in
  the error; bind failures fail with the configured address. If startup fails
  after the index opened, normal drop order stops the index service.

### Read-only SQLite access

The API opens its own SQLite connections with `SQLITE_OPEN_READ_ONLY` and
`SQLITE_OPEN_NO_MUTEX`, sets a five-second `busy_timeout`, enables
`PRAGMA query_only = ON` and `PRAGMA foreign_keys = ON`, and requires
`user_version = 1` to match the E1 schema. It never sets `journal_mode` or
`synchronous`, never creates a schema, and never checkpoints or writes the
database. Each HTTP worker opens and drops its own read-only connection, so
queries run in parallel with the existing E1 writer connection and other
readers under WAL. Queries are bounded, parameterized, and use deterministic
ordering; camera supervisors and the event consumer never touch SQLite or the
API.

### Endpoints, query parameters, and JSON schema

All successful responses are JSON objects; all errors are JSON objects of the
form:

```json
{"error":{"code":"invalid_query","message":"limit must be between 1 and 200"}}
```

Error codes are `bad_request`, `invalid_query`, `invalid_id`, `not_found`,
`method_not_allowed`, `request_timeout`, `request_too_large`, and
`internal_error`. Read failures log the database path to stderr and return a
generic `500` JSON error without exposing SQL details.

#### `GET /health`

Returns `200 OK` with index health/status counts:

```json
{"status":"ok","version":"0.1.0","frames":42,"detections":87}
```

The counts come from the read-only database. This endpoint accepts no query
parameters.

#### `GET /frames`

Lists saved-frame summaries, newest first, with deterministic tie-breaking:

```sql
ORDER BY timestamp_unix_ns DESC, camera_id ASC, filename ASC
```

Optional query parameters (unknown, duplicate, empty, malformed, or
non-UTF-8 values return `400 invalid_query`):

| Parameter | Meaning |
|---|---|
| `camera` | Exact `camera_id` match; must not be empty |
| `label` | Frames with at least one detection whose `label` matches exactly; must not be empty. Uses `EXISTS` so frames are not duplicated and `detection_count` still counts all detections |
| `from_unix_ns` | Inclusive lower bound on `timestamp_unix_ns` (non-negative integer) |
| `to_unix_ns` | Inclusive upper bound on `timestamp_unix_ns` (non-negative integer); `from_unix_ns` must not exceed it |
| `limit` | Page size in `1..=api.max_limit`; defaults to `api.default_limit` |
| `offset` | Non-negative offset up to `MAX_API_OFFSET` (`1_000_000`); defaults to `0` |

Response:

```json
{
  "frames": [
    {
      "id": 7,
      "camera_id": "cam0",
      "filename": "frame00000007.jpg",
      "raw_filename": "frame00000007_raw.jpg",
      "timestamp": "2026-12-14T12:34:56.123456789Z",
      "timestamp_unix_ns": 1797251696123456789,
      "width": 640,
      "height": 360,
      "detection_count": 2
    }
  ],
  "limit": 50,
  "offset": 0,
  "count": 1,
  "has_more": false
}
```

The query fetches at most `limit + 1` rows to compute `has_more` without an
unbounded count query. `raw_filename` is `null` when raw frames were not saved.
All SQL values are bound parameters; the dynamic SQL only adds fixed clauses
for present filters.

#### `GET /frames/{id}`

Fetches one indexed frame by its positive integer database `id`, including its
detections in insertion order (`detections.id ASC`):

```json
{
  "id": 7,
  "camera_id": "cam0",
  "filename": "frame00000007.jpg",
  "raw_filename": null,
  "timestamp": "2026-12-14T12:34:56.123456789Z",
  "timestamp_unix_ns": 1797251696123456789,
  "width": 640,
  "height": 360,
  "detections": [
    {
      "label": "person",
      "class_id": 0,
      "score": 0.91,
      "box": {"x": 10, "y": 20, "width": 30, "height": 40},
      "normalized_box": {"xmin": 0.1, "ymin": 0.2, "xmax": 0.3, "ymax": 0.4}
    }
  ]
}
```

Non-numeric, zero, negative, or out-of-range ids return `400 invalid_id`.
Missing frames return `404 not_found`. Query parameters on this endpoint are
rejected with `400 invalid_query`.

There are no mutation endpoints and no sidecar parsing in the API. The initial
E3 API did not serve JPEG files; [ADR 0013](0013-api-images-metrics-cursors.md)
adds opt-in, path-safe saved-image routes, API metrics, and cursor pagination
without changing the read-only default or the existing JSON response fields.
Unknown routes return `404 not_found`.

### Security and scope

The default bind is loopback. The API has no TLS, authentication,
authorization, keep-alive, CORS, or streaming media support; binding a public
interface or placing it behind an authenticated reverse proxy is an explicit
operator decision. Responses expose camera/frame metadata and detections from
the index, so the default loopback bind and existing filesystem permissions
are the security boundary. The API is read-only by construction: only
`SELECT` queries run over read-only SQLite connections.

## Consequences

Positive:

- Saved frames and detections recorded by E1 are queryable without walking
  directories, opening JPEGs, or requiring metadata sidecars.
- No new dependencies, no async runtime in supervisors, and no changes to the
  media pipeline or camera supervision.
- Read-only SQLite connections, parameterized queries, bounded pages, bounded
  workers, request deadlines, strict routes/methods/queries, and JSON errors
  keep the endpoint predictable under malformed or slow clients.
- Disabled defaults preserve every existing behavior; explicit setup failures
  fail fast with clear path/address errors.

Negative:

- The API requires `index.enabled = true`; it does not backfill old frames and
  cannot query indexes with other schema versions.
- Offset pages are capped at `offset <= 1_000_000`; the original E3 API had no
  total count, sorting selection, or full-text search. [ADR 0013](0013-api-images-metrics-cursors.md)
  adds opaque cursor pagination while preserving bounded offset paging, and
  [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md) adds opt-in filtered
  totals (`include_total=true`) and newest/oldest sorting (`sort=...`).
- Each request opens a fresh read-only SQLite connection and decodes its JSON
  in a worker thread; this is simple and isolated but slightly more expensive
  than a connection pool.
- No TLS/auth, keep-alive, compression, or HTTP/2; keep loopback or front it
  with a trusted reverse proxy.
- `/health` runs two `COUNT(*)` queries, which may take longer on a very large
  index; it remains bounded to one worker and does not affect index writes or
  cameras.

## Alternatives Considered

### Axum on a Tokio runtime

Axum would provide richer routing and HTTP handling, but adds an async runtime
and dependency tree for three read-only endpoints. The existing daemon uses
standard-library threads and already has a small dependency-free HTTP server
for B4. A hand-written listener with strict limits is sufficient here and
avoids introducing async into the project. If the API grows to streaming,
WebSockets, authentication, or many routes, revisit an HTTP crate on an
isolated runtime without touching camera supervisors.

### Querying SQLite from the metrics/event thread or camera supervisors

Rejected: disk/SQLite work on those threads could delay event consumption,
metrics updates, or camera supervision. The API owns separate worker threads,
and read-only WAL readers do not block the E1 writer connection.

### Opening a read-write connection or writing the database from the API

Rejected: the API is read-only and must not risk schema changes, checkpoints,
or accidental mutation. Read-only flags plus `query_only` enforce this at the
SQLite layer.

### Generic filtering with a query language

Rejected for E3: fixed parameters (`camera`, `label`, time range, limit,
offset) cover the expected queries with strict validation and indexed
predicates. A query language would expand parsing and security scope; E4 or a
future endpoint can add richer filters deliberately.

## Follow-up

- Done in [ADR 0013](0013-api-images-metrics-cursors.md): opt-in path-safe
  saved-frame image/raw serving (`api.serve_images`, default false), API
  request/lifecycle metrics in the existing Prometheus endpoint, and opaque
  cursor pagination for `/frames` while keeping offset paging and existing
  JSON response fields.
- Done in [ADR 0014](0014-web-ui.md): an embedded read-only web UI under
  `/ui` (`api.serve_ui`, default false) consuming `/health`, `/cameras`,
  `/labels`, `/frames`, `/frames/{id}`, and, when enabled, `/frames/{id}/image`
  and `/frames/{id}/raw`.
- Done in [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md): opt-in
  filtered totals, newest/oldest sorting with versioned cursors, single byte
  range responses for image/raw routes, `/frames/{id}/neighbors` detail
  context reconstruction, and trusted reverse-proxy/TLS/auth deployment
  documentation ([`docs/deployment.md`](../deployment.md)). Generated
  thumbnails remain deferred.
- Consider connection reuse/pooling if request volume grows; keep result and
  worker bounds.
- If public deployment is needed, use the documented trusted reverse-proxy
  boundary with TLS, authentication, and rate limiting; built-in TLS/auth is
  still not part of the daemon.
- Covered by tests: config defaults/validation, read-only query filtering,
  ordering, pagination and JSON schema, HTTP method/route/query/malformed/
  oversized/limit handling, slow-client isolation, connection limit, busy
  timeout/concurrent WAL readers, bind failure, startup with unusable index,
  disabled API bind behavior, graceful daemon shutdown, and an end-to-end CPU
  daemon test that indexes saved frames and queries them through the API.
