# ADR 0015: API/UI Follow-ups, Range Responses, and the Reverse-Proxy Boundary

- Status: Accepted
- Date: 2026-12-15
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0008](0008-raw-frames.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0011](0011-sqlite-index.md)
  - [ADR 0012](0012-http-query-api.md)
  - [ADR 0013](0013-api-images-metrics-cursors.md)
  - [ADR 0014](0014-web-ui.md)

## Context

E3/E4 left five additive follow-ups for the read-only API and embedded UI:

1. honest filtered totals for `GET /frames`;
2. configurable sorting while keeping newest-first default behavior;
3. practical, path-safe thumbnail and/or HTTP range support for saved images;
4. deployment documentation for a trusted TLS/authentication reverse proxy;
5. frame-detail deep-link result-set reconstruction without breaking existing
   `#/frames/{id}` hash routes.

The existing API is disabled by default, loopback-bound, read-only, and has no
TLS/auth. Existing routes, JSON/image response shapes, defaults, filters,
cursors, limits, CSP/security headers, file canonicalization, and media/camera/
index behavior must remain intact.

## Decision

### Filtered totals

`GET /frames` accepts an optional `include_total=true|false` parameter,
defaulting to `false`. When true, the response adds a `total` integer: the
number of indexed frames matching the camera/label/time filters, independent of
`limit`, `offset`, and `cursor` pagination. When false or omitted, the response
body is unchanged and the `total` field is omitted. Invalid values return `400
invalid_query`.

This is deliberately opt-in: filtered counts require an extra bounded `COUNT(*)`
query with the same parameterized predicates and can be more expensive than the
page query on large indexes, especially with label `EXISTS` filters. Clients
that do not need totals (including the latest-frame poll) do not pay for it.
The UI's frames browser requests `include_total=true` and shows an honest
"Showing X of Y matching frames" label.

### Configurable sorting and cursors

`GET /frames` accepts an optional `sort=newest|oldest` parameter, defaulting to
`newest`:

- `newest`: `timestamp_unix_ns DESC, camera_id ASC, filename ASC` (the existing
  default and existing cursor ordering);
- `oldest`: `timestamp_unix_ns ASC, camera_id ASC, filename ASC`.

The default order, response fields, offset paging, and v1 cursors are
unchanged. The existing `v1.` opaque cursor prefix and payload format stay for
`sort=newest`. Sorted traversal uses a versioned `v2.` cursor that encodes the
same keyset position for the ascending order. A cursor's ordering must match
the request's `sort`; supplying `sort=oldest` with a `v1.` cursor, a `v2.`
cursor without `sort=oldest`, or a mismatched pair returns `400 invalid_query`.
As with existing cursors, clients must reuse filters and sort across a
traversal. Invalid sort values return `400 invalid_query`.

The index query uses the same keyset tie-breaking within equal timestamps for
both orders, so pruning and equal timestamps neither duplicate nor skip rows.
The UI adds a Newest first/Oldest first selector persisted as `sort=oldest` in
the hash only when non-default.

### Single byte-range responses for saved images

The existing opt-in `GET /frames/{id}/image` and `GET /frames/{id}/raw` routes
support a single HTTP byte range (`Range: bytes=start-end`, `bytes=start-`,
`bytes=-suffix`). Rules:

- `api.serve_images = false` still returns `404 not_found` before SQLite,
  filesystem, id/query, or Range work.
- Routes remain GET-only, reject query parameters with `400 invalid_query`,
  validate ids with `400 invalid_id`, and keep the existing SQLite-row path
  resolution, safe component checks, managed filename patterns, symlink/
  canonicalization checks under `output.root`, and JSON `404` behavior.
- Full responses remain `200 OK` with `Content-Type: image/jpeg`,
  `Content-Length`, and `Connection: close`, and now also include
  `Accept-Ranges: bytes` and `X-Content-Type-Options: nosniff`. The body still
  streams in bounded 64 KiB chunks with request-deadline/shutdown checks.
- Valid satisfiable ranges return `206 Partial Content` with `Content-Range:
  bytes start-end/total`, range `Content-Length`, `Accept-Ranges: bytes`,
  `X-Content-Type-Options: nosniff`, and only the requested bytes.
- Syntactically invalid, duplicate, multi-range, or unsupported-unit Range
  headers return `400 invalid_range`; valid but unsatisfiable ranges (start at
  or past EOF, reversed bounds, zero suffix, empty file) return `416 Range Not
  Satisfiable` with `Content-Range: bytes */total` and JSON error code
  `range_not_satisfiable`.
- Range support does not change `api.serve_images` gating, route paths, or
  path-safety canonicalization.

No generated thumbnail rows/files or `/thumbnail` route are added now:
producing thumbnails would require either a new image-decoding/scaling
dependency or a second derived-file lifecycle with its own naming, pruning,
retention, and stale-file rules. Range requests are self-contained and useful
for resumable/partial fetches; the UI continues to use the existing full-image
routes lazily.

API metrics keep all existing fixed route/status series and add additive fixed
status labels `206` and `416` for range responses. Paths, query values, and Range headers never enter metric labels. `invalid_range` responses count in
`pharus_api_query_errors_total` like other query validation errors.

### Frame-detail deep-link context

Add one additive read-only endpoint:

```text
GET /frames/{id}/neighbors
```

It accepts the existing frame filters and ordering as strict query parameters:
`camera`, `label`, `from_unix_ns`, `to_unix_ns`, and `sort`. Pagination and
totals parameters (`limit`, `offset`, `cursor`, `include_total`) are rejected
with `400 invalid_query`, as are unknown/duplicate/malformed values. The route
is GET-only, uses the existing bounded workers and read-only SQLite connections,
returns JSON errors/404 for missing ids, and is classified under the existing
fixed `unknown` API metric route label like the other helper endpoints.

Response:

```json
{
  "id": 7,
  "in_result": true,
  "position": 3,
  "total": 10,
  "previous": { "...FrameSummary..." },
  "next": { "...FrameSummary..." }
}
```

`total` is the filtered result-set count. `previous`/`next` are the adjacent
frame summaries in the requested filtered ordering (`null` at edges);
`position` is one-based when the frame matches the filters. If the frame exists
but is excluded by filters, `in_result` is false, `position`/`previous`/`next`
are `null`, and `total` still reports the filtered count. Missing frame ids
return `404 not_found`. Tie-breaking matches `GET /frames` for both sorts.

The UI encodes the frames browser filter/sort/cursor state into optional query
parameters on detail hashes (`#/frames/{id}?camera=...&sort=oldest...`) and keeps
plain `#/frames/{id}` working with defaults. In-session Previous/Next still uses
the loaded in-memory result set first; when a frame is opened directly or is
not in memory, the detail view calls `/frames/{id}/neighbors` to reconstruct
position and adjacent frames, preserving the same context query on navigation
and the back link. If reconstruction fails, the detail view still renders the
frame and shows a retryable context error.

### Trusted reverse-proxy and TLS/authentication boundary

The daemon remains loopback-default with no built-in TLS, authentication,
authorization, CORS, or access logs. Deployment documentation in
[`docs/deployment.md`](../deployment.md) covers placing the API/UI behind a
trusted TLS-terminating reverse proxy that enforces authentication (basic auth
or an SSO/OIDC proxy), rate limits, and network controls, while Pharus binds
`127.0.0.1`. The proxy must preserve `Range`/`Content-Range` headers and pass
the UI and API under one same-origin host so relative UI requests and CSP keep
working. Pharus does not trust `X-Forwarded-*` headers; its security boundary
remains the loopback/proxy boundary and filesystem permissions on
`output.root`. The metrics listener stays separately loopback-bound and should
not be exposed through the public proxy.

## Consequences

Positive:

- Clients and the UI can show an honest filtered total without changing
  default `/frames` responses or paying for counts when unneeded.
- Oldest-first sorting works with stable keyset cursors and preserves the
  default newest-first API and v1 cursor compatibility.
- Single-range image/raw responses enable partial fetch/resume with the same
  path-safety, gating, timeout, and chunked-streaming guarantees.
- Direct detail links carry/reconstruct useful result-set context and show
  honest position/total or not-in-result state.
- Deployment guidance makes the existing no-TLS/no-auth boundary explicit
  without adding a web server or auth subsystem to the daemon.

Negative:

- `include_total=true` runs an extra filtered count query; the UI frames
  browser pays that cost while the latest poll does not.
- The API adds a `v2.` cursor flavor for sorted traversal and two additive
  metric status labels (`206`, `416`); clients must reuse sort with cursors.
- No generated thumbnails/cache layer; full images are still transferred for
  cards. Range support covers partial/resumable requests, not resized bytes.
- Deep-link reconstruction issues one extra helper request for out-of-memory
  detail views and reconstructs the filtered ordering, not an exact prior
  loaded cursor page.
- TLS/authentication/rate limiting remain operator/proxy responsibilities;
  direct exposure of the daemon listener is still unsupported.

## Alternatives Considered

### Always returning `total` from `GET /frames`

Rejected as the default because it changes every response body and adds a count
query to hot polls such as `/frames?limit=1`; opt-in `include_total=true` keeps
default responses and work unchanged while giving the UI honest totals.

### Sorting by arbitrary columns or exposing cursor internals

Rejected: arbitrary sort keys complicate indexes, keyset predicates, and
validation. `newest`/`oldest` covers the UI need with deterministic tie-breaking
and an explicit versioned cursor flavor.

### Serving thumbnails from a separate derived-file tree

Deferred: it needs image decoding/resizing and a second lifecycle for derived
files (naming, caps, retention, invalidation) that would touch output/index
concerns beyond this follow-up. Range support is additive and path-safe now.

### Reconstructing detail navigation by scanning all `/frames` pages client-side

Rejected: unbounded page walking can be expensive and race with pruning.
`/frames/{id}/neighbors` asks SQLite for the adjacent keyset rows and filtered
count directly in bounded work, with the same filters as the list.

### Adding built-in TLS/authentication or CORS to the daemon

Rejected for this follow-up: it would add certificate/secret management, user
models, and HTTP stack complexity to a small read-only loopback service.
Document a trusted reverse-proxy boundary instead and keep the daemon
minimal.

## Follow-up

- Covered by Rust tests: index/API filtered totals and omission by default,
  newest/oldest ordering with v1/v2 cursor traversal and mismatch rejection,
  `/frames/{id}/neighbors` filtered/sorted context and not-in-result/missing
  cases, single-range 206/416/400 responses plus header and security checks,
  and metrics series for 206/416. Frontend tests cover sort/total UI, context
  detail links, deep-link reconstruction, not-in-result state, and context
  retry. See [ADR 0014](0014-web-ui.md) for UI behavior and
  [`docs/deployment.md`](../deployment.md) for proxy/TLS/auth guidance.
- Still deferred: generated thumbnails/caching, connection pooling/keep-alive,
  compression, built-in auth/TLS, live streaming/WebRTC, and numbered pages.
