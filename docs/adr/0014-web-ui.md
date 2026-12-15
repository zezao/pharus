# ADR 0014: Embedded Read-Only Web UI

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0008](0008-raw-frames.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0011](0011-sqlite-index.md)
  - [ADR 0012](0012-http-query-api.md)
  - [ADR 0013](0013-api-images-metrics-cursors.md)

## Context

Roadmap item E4 asks for a practical minimal read-only web UI for Pharus. The
E3 API ([ADR 0012](0012-http-query-api.md)) and its follow-ups
([ADR 0013](0013-api-images-metrics-cursors.md)) already expose `/health`,
filtered cursor-paginated `/frames`, `/frames/{id}` with detections, and
opt-in path-safe `/frames/{id}/image` and `/frames/{id}/raw`. The daemon has no
async runtime, no HTTP framework, and no external web assets.

The UI must stay a small application-layer consumer of the existing read-only
index API. It must not change media pipelines, camera supervision, saved-frame
output, sidecars, naming, filters, raw pairing, caps, retention, stats, events,
or index writes. It must also keep every existing API route, response, and
default unchanged, and normal `cargo build` must not require a Node toolchain.

No live video, WebRTC, HLS, or streaming endpoint is part of E4. The UI shows
saved frames from the index, not camera feeds. A future native GStreamer
WebRTC live view remains a separate roadmap concern.

## Decision

### Frontend stack and build

Use **Preact + TypeScript + Vite** under `web/`:

- Preact keeps the runtime and dependency footprint small while providing a
  component model, hooks, and JSX sufficient for this read-only app.
- TypeScript and strict compiler settings catch API/schema mistakes and keep
  URL, time, and rendering helpers testable.
- Vite produces a small static bundle with `base: '/ui/'`, fixed output
  filenames (`web/dist/index.html`, `web/dist/assets/app.js`,
  `web/dist/assets/app.css`, `web/dist/favicon.svg`), no source maps, no
  external assets, and no inline script or style injection.
- `web/dist` is committed. The Rust binary embeds those exact files with
  `include_bytes!` through an explicit allowlist in `src/ui.rs`, so a normal
  `cargo build` or `cargo test` needs no Node installation and the UI never
  reads the repository or filesystem at runtime.
- Developers rebuild with `npm --prefix web ci && npm --prefix web run build`
  and run frontend tests with `npm --prefix web test`. Node is only a
  development/rebuild dependency. `package.json`, the lockfile, TypeScript
  configuration, Vite configuration, and source stay in `web/`.

The frontend uses same-origin relative requests only. All server values are
rendered through Preact text/JSX nodes (never `innerHTML` or
`dangerouslySetInnerHTML`), so index labels, filenames, and other strings are
escaped by construction. There are no CDN scripts, external fonts, remote
images, or third-party runtime assets.

### Configuration and serving

Add `api.serve_ui`, a boolean defaulting to `false`:

```toml
[api]
enabled = true
serve_ui = true    # default false; serves the embedded read-only UI under /ui
```

Rules:

- `api.serve_ui = true` requires `api.enabled = true` (and therefore
  `index.enabled = true`, per ADR 0012). Invalid combinations fail
  `Config::validate` before listeners or cameras start.
- The UI is served by the existing API listener only; there is no second
  listener, thread, or socket. Existing API routes and defaults are unchanged.
- When `api.serve_ui = false`, `/ui`, `/ui/`, and `/ui/...` return the normal
  JSON `404 not_found` before any SQLite, filesystem, or asset work. No output
  root or index file is inspected for these routes.
- When enabled, the static allowlist is exact: `/ui`, `/ui/`, and
  `/ui/index.html` serve the HTML shell; `/ui/assets/app.js`,
  `/ui/assets/app.css`, and `/ui/favicon.svg` serve the embedded JS, CSS, and
  icon with explicit content types. Unknown paths, encoded or literal
  traversal, extra slashes, and arbitrary files return JSON `404 not_found`.
  There is no filesystem path derivation and no sidecar or directory serving.
- UI routes accept only `GET`, reject any query parameters with `400
  invalid_query`, and use the API's existing bounded workers, request deadline,
  header limit, connection bound, and shutdown checks. Embedded asset bodies
  are written in bounded chunks with deadline/shutdown checks.
- Successful UI responses include the same-origin CSP
  `default-src 'self'; img-src 'self'; script-src 'self'; style-src 'self'`,
  `X-Content-Type-Options: nosniff`, and `Cache-Control: no-cache`, with
  `Connection: close` and `Content-Length`. UI error responses under `/ui`
  also carry the CSP and nosniff headers.
- The UI uses hash-based static routes such as `/ui/#/frames`,
  `/ui/#/frames/{id}`, and `/ui/#/latest`, so no history-API fallback or
  server-side route rewriting is needed. Images and raw siblings remain behind
  `api.serve_images = true` and the existing path-safe image routes.

The API remains loopback-default and has no built-in TLS, authentication,
authorization, CORS, keep-alive, compression, or sidecar serving. Enabling the
UI does not add any of those; single byte-range responses are added separately
in [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md). Keep the listener
on loopback or front it with a trusted authenticated proxy; filesystem
permissions and `output.root` remain part of the image-serving boundary.

### Minimal helper endpoints

Add two read-only JSON helpers over the same index and worker model:

- `GET /cameras` returns
  `{"cameras":[{"camera_id":"cam0","frame_count":3,"latest_timestamp":"...Z","latest_timestamp_unix_ns":1700000000000000000}, ...]}`,
  ordered by `camera_id ASC`, with each camera's indexed frame count and latest
  indexed timestamp. An empty index returns `{"cameras":[]}`.
- `GET /labels` returns `{"labels":["car","person", ...]}`, distinct indexed
  detection labels ordered by label `ASC`. An empty index returns
  `{"labels":[]}`.

Both routes accept only `GET`, reject query parameters with `400
invalid_query`, use fresh read-only SQLite connections with `query_only`, never
write/checkpoint the database, and return the existing JSON error schema on
failures (`500 internal_error` without SQL details). Existing `/health`,
`/frames`, `/frames/{id}`, `/image`, and `/raw` behavior is unchanged.

Existing fixed-label `pharus_api_*` Prometheus metrics and their route/status
series are unchanged; helper and UI requests use the existing `unknown` route
label, and paths/query values never enter Prometheus labels.

### UI behavior and safety

- **App shell:** dark-first Operations Console styled with the Bounding-Box
  Beacon local SVG mark (shared by the header and favicon), compact sticky
  56px top bar, Pharus identity/version, `/health` status badge and frame/
  detection totals, Frames/Latest navigation, and a persisted light/dark
  toggle via CSS custom properties. Uses system sans/mono stacks with inline
  SVG icons only; no external fonts or assets are loaded.
- **Frames browser:** camera and label selects loaded from `/cameras` and
  `/labels`, segmented UTC presets plus custom `from`/`to` UTC inputs
  accepting `YYYY-MM-DD HH:MM:SS UTC` and `YYYY-MM-DDTHH:MM:SS`, page size,
  Clear/Apply actions, and a 3/2/1-column responsive card grid with annotated
  image when available, camera badge, RAW badge only when a raw sibling exists,
  UTC timestamp, filename, and detection count. Cursor pagination uses
  `next_cursor` (`Load more`, no numbered total pages) with `Back to newest`
  and preserves filter/cursor state in the hash URL. Loading skeleton, empty,
  error/retry, and image-unavailable placeholder/banner states are explicit.
- **Frame detail:** desktop 68/32 split (stacked on narrow screens), large 16:9
  annotated image from `/frames/{id}/image`, annotated/raw toggle with a
  disabled Raw control and note when no raw sibling exists, frame metadata
  including full UTC and Unix-ns timestamps, compact detections table (label
  with class dot/class id, score, pixel and normalized boxes), optional
  client-side SVG detection-box overlay for the Raw view using `normalized_box`
  with label-colored boxes and label+score chips (annotated images already have
  the pipeline-drawn boxes), and Previous/Next navigation within the loaded
  result set including `[`/`]` keyboard shortcuts.
- **Latest saved frame:** clearly labeled as the newest saved detection frame,
  not live video. Optional segmented auto-refresh (off/2/5/10 seconds) polls
  the existing `/frames?limit=1` endpoint with optional camera/label filters,
  supports manual refresh, pauses while the tab is hidden, prevents overlapping
  requests, and keeps the last good frame on transient errors while showing
  status/error text. When the newest frame id changes, it fetches the existing
  `GET /frames/{id}` detail to populate the detected objects table (the
  annotated JPEG already carries the pipeline-drawn boxes, so the client does
  not add a second overlay) and offers an Open in Frame Detail action.
- **Graceful degradation:** an image 404 (disabled `api.serve_images`, pruned
  or stale row/file, missing raw sibling) renders an explicit image-unavailable
  placeholder without exposing paths or sidecars. The UI never requests
  sidecars or arbitrary files.
- No live video/WebRTC is implemented. The hash routes and panel layout leave
  room for a future live view, but no streaming routes or media pipeline changes
  are added now.

### Deferred live direction

Future live viewing belongs to roadmap F6 and should use native GStreamer
WebRTC components (for example GStreamer's WebRTC elements or a dedicated
native WebRTC sink/pipeline path) rather than adding an external restreamer such
as go2rtc as a required Pharus component. That work needs its own design and
ADR covering signalling, authentication/TLS, browser codec compatibility, and
separation from camera supervision; E4 intentionally implements none of it.

## Consequences

Positive:

- Operators get a useful read-only saved-frame browser and latest-frame view
  from the existing API/index without changing media pipelines, camera
  supervision, or output behavior.
- Embedding committed production assets keeps `cargo build` Node-free, avoids
  runtime filesystem reads for UI serving, and makes the served file set an
  explicit auditable allowlist.
- Strict CSP, nosniff, same-origin requests, text-only rendering, hash routing,
  and exact route matching keep the browser surface small.
- Disabled defaults preserve all existing API and daemon behavior; helper
  endpoints are additive and read-only.

Negative:

- `web/dist` is a committed build artifact that must be rebuilt when frontend
  source changes, and Node/Vite/Vitest are development dependencies for UI
  changes.
- The UI is not live video, has no WebRTC/streaming, and latest refresh is
  polling of saved index frames (not sensor time or real-time video).
- Images are full JPEGs with no generated thumbnails or CDN/cache layer; the
  image/raw routes gain single byte-range support in
  [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md), and there is still
  no built-in auth/TLS, keep-alive, or compression. The frames browser adds
  `newest`/`oldest` sorting and honest filtered totals via the additive API
  options.
- Recent loaded results for Previous/Next detail navigation live in browser
  memory; a direct deep link to `/ui/#/frames/{id}` reconstructs filtered
  position and adjacent frames through the additive
  `/frames/{id}/neighbors` endpoint and context query parameters in
  [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md).
- Helper and UI requests are aggregated under the existing `unknown` API route
  metric label to keep the existing fixed metric series unchanged; per-route
  UI/helper metrics can be added separately if needed.

## Alternatives Considered

### React, Svelte, or a larger framework

Rejected for E4: React adds a larger runtime and build footprint for a small
read-only UI; Svelte would also work but Preact provides a smaller JSX/TS model
with a mature testing story and minimal bundle size. Vanilla server-rendered
HTML was also considered, but a small componentized client app makes cursor
state, filters, detail overlay, and latest polling cleaner and testable under
CSP without server-side templates.

### Serving `web/dist` from the filesystem at runtime

Rejected: it would require runtime filesystem reads, path handling, and an
unnecessary deployment asset directory. Embedding explicit files at compile
time fits the single binary, keeps disabled routes free of asset I/O, and makes
the allowlist exact.

### A separate UI listener or dev/static server in production

Rejected: one API listener keeps configuration simple and preserves the
existing loopback/default boundary. A separate port adds another thing to bind,
authenticate, and document.

### External CDN, fonts, or images

Rejected: same-origin CSP and offline/self-contained operation are required;
all styles, JS, and the favicon are embedded.

### Client-side history routing or server route rewriting

Rejected: hash routes need no server fallback behavior and cannot be confused
with arbitrary path serving. Deep links like `/ui/#/frames/{id}` are safe and
static.

### Implementing live WebRTC now or using go2rtc/MediaMTX

Rejected for E4: live streaming is explicitly out of scope and would add media
pipeline branches, signalling, codecs, and auth/TLS concerns. Prefer native
GStreamer WebRTC components when F6 is designed.

### Adding query parameters to helper endpoints or mutation routes

Rejected: E4 only needs the two small indexed lookups; the UI keeps filtering
on `/frames`. There are no mutation endpoints.

## Follow-up

- Covered by tests: config defaults/validation and all example config parsing;
  embedded allowlist/header/content-type/GET-only/query/disabled/unknown/
  traversal/slow-client/shutdown UI route behavior; `/cameras` and `/labels`
  read-only ordering, empty results, method/query errors, and existing API
  compatibility; frontend URL/filter/cursor-state, UTC input formats,
  dark-first theme persistence/toggle, latest auto-refresh/no-overlap/hidden-
  pause/last-good-frame plus detail fetch/detected objects, frame-detail
  keyboard navigation/overlay/raw-disabled/escaping, and error/empty/image-
  unavailable states; and an end-to-end CPU daemon test serving `/ui`,
  assets, helper endpoints, latest `/frames?limit=1`, images/raw, and clean
  SIGINT shutdown.
- [ADR 0015](0015-api-ui-follow-ups-and-proxy-boundary.md) adds newest/oldest
  sorting, honest filtered totals, detail deep-link result-set reconstruction,
  and single byte-range image/raw responses.
- Remaining limitations: no live video/WebRTC/streaming, no generated
  thumbnails/cache, no built-in TLS/auth or CORS, no keep-alive/compression, no
  numbered pages, and no server-side persistence. A future live view and
  reverse-proxy/TLS deployment remain separate designs; deployment guidance is
  in [`docs/deployment.md`](../deployment.md).
