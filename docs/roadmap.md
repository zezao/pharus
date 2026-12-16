# Roadmap: Possible Later

Everything here is **not** in Phase 1. Phase 1 saves frames that contain a
detection, as described in [RFC 0001](rfc/0001-phase1-detection-frames.md).

Each item says why it waits and, where known, how to build it with native
GStreamer or NNStreamer components first, so the Rust code stays small. The
"native hint" entries are ideas to verify, not tested designs.

## Suggested order

1. Disk safeguards (A1, A2): done as optional output settings; the defaults
   still keep every frame.
2. Demo/GIF polish (G2); the CI asset cache (G1) is done.
3. Observability: structured metadata (B1), Rust detection decoding (C1),
   label filters (A4), raw frames (A6), per-camera statistics (B2), typed
   events (B3), the Prometheus metrics endpoint (B4), the SQLite index (E1),
   the read-only HTTP query API (E3) with image serving, API metrics, cursor
   pagination, filtered totals, sorting, and image range requests, the
   embedded read-only web UI (E4) with deep-link result-set context,
   optional motion gating (C2), and optional object tracking with lifecycle
   events (C3) are done.
4. Recording (D1) and the remaining detection/application features (C, E).
5. Platform work (F) and the engineering experiments (G3, G4) as interest
   dictates.

## A. Output and disk safety

| # | Item | Why later | Native hint |
|---|---|---|---|
| A1 | Disk cap per camera | **Done, optional:** `output.max_files_per_camera` | `multifilesink max-files=N` caps files written by the current run. The supervisor also prunes on startup, every second while capped, and on stop, which covers earlier runs. Caps count frames; matching `.json` sidecars are removed with deleted frames |
| A2 | Retention (age or total size, across restarts) | **Done for age, optional:** `output.retention_days` | The supervisor scans the camera directory at startup, every 60 s while retention is the only limit, and on stop; only `frame*.jpg` files and their matching `.json` sidecars are touched |
| A3 | Cooldown between saved frames | **Done, optional:** `output.cooldown_seconds` | The save branch's `videorate` target becomes `1/N`; detection and display rates are unchanged |
| A4 | Label filters (for example `person`, `car` only) | **Done, optional:** `output.label_filter = ["person", "car"]` | Reuses the C1 Rust decoder and `appsink` branch; the native score gate, drawing, encoding, and sink stay in place. Filtered modes stage `frame_pending%08d.jpg`; the supervisor renames matching frames to collision-safe counter/timestamp names and removes rejected pending files. Unknown labels and unsupported decoder modes fail at startup; metadata sidecars stay opt-in. See [ADR 0007](adr/0007-label-filters.md) |
| A5 | Timestamped file names | **Done, optional:** `output.naming = "timestamp"`; counter names remain the default | `multifilesink post-messages=true` writes a staging counter, and the supervisor renames each completed file to a UTC `frame_YYYYMMDDTHHMMSS.NNNNNNNNNZ.jpg` with a collision suffix. Caps and retention recognize both naming styles. Optional metadata sidecars share the stem and collision suffix. See [ADR 0005](adr/0005-saved-frame-output.md) |
| A6 | Raw frames in addition to annotated ones | **Done, optional:** `output.raw_frames = true` | Adds a native raw branch from the source before the overlay, paired with the annotated branch through `tensor_mux`/`tensor_demux` and saved as `<stem>_raw.jpg` by a second `jpegenc`/`multifilesink`. The supervisor pairs staging completion messages by PTS, renames or discards pairs together, writes matching raw sidecars when metadata is on, and counts annotated/raw pairs as one logical frame for caps/retention. See [ADR 0008](adr/0008-raw-frames.md) |

## B. Observability

| # | Item | Why later | Native hint |
|---|---|---|---|
| B1 | Structured metadata (JSON next to each JPEG) with labels, scores, boxes, time | **Done, optional:** `output.metadata = true` (default `false`) | Adds an `appsink` branch on the detector output and decodes tensors in Rust (see C1). Writes `<jpeg-stem>.json` in both counter and timestamp modes with labels/classes, scores, boxes, and UTC time; collision-safe across restarts and mode changes, removed with pruned frames, and never overwrites unrelated files. See [ADR 0006](adr/0006-structured-detection-metadata.md) |
| B2 | Statistics and counters per camera (frames in, dropped, detections, latency) | **Done:** periodic and on-stop stats logs; `supervision.stats_interval_seconds = 60` by default, 0 disables | Native `videorate` `in`/`out`/`drop`, `queue` current levels, `tensor_filter` `latency=1`, and `multifilesink` sink stats; the supervisor reuses the detection `appsink` decoder for detection counts and accumulates deltas across pipeline restarts. See [ADR 0009](adr/0009-camera-statistics.md) |
| B3 | Typed event model with a bounded non-blocking channel to a consumer | **Done:** `DaemonEvent`, `EventPublisher`/`EventReceiver` on bounded `std::sync::mpsc::sync_channel`, non-blocking `try_send`, explicit drop counters, ordered `EventConsumer` and graceful drain | No async runtime; camera supervisors only `try_send` and never block on consumers. See [ADR 0010](adr/0010-events-and-metrics.md) |
| B4 | Metrics endpoint (Prometheus style) | **Done, optional:** `metrics.enabled = false` by default, loopback `bind = "127.0.0.1:9100"`, bounded `event_queue_capacity = 256` | Dependency-free `std::net::TcpListener` serves `GET /metrics` in Prometheus text format from B2 `CameraStats` plus lifecycle/event/process health counters and additive fixed-label API metrics (`pharus_api_*`); slow/malformed clients are isolated and bind failures fail fast. See [ADR 0010](adr/0010-events-and-metrics.md) and [ADR 0013](adr/0013-api-images-metrics-cursors.md) |
| B5 | Benchmark table: CPU %, latency, and frame delivery for 1, 2, and 4 cameras on the Coral and on the CPU | **Done:** Spike 0001 has both full tables and the README has the summary | The `spikes/shared-detector` harness produced the 1 / 2 / 4 CPU runs; re-run it after upgrades |

## C. Detection features

| # | Item | Why later | Native hint |
|---|---|---|---|
| C1 | Detection decoding in Rust (structured detections) | **Done:** `src/metadata.rs` decodes SSD four-tensor output plus YOLOv5/v8/v10 tensors from an `appsink` branch when `output.metadata = true` or `output.label_filter` is set; unit-tested | Supervisor-owned appsink with no streaming-thread callbacks; static tensor memories or flexible `GstTensorMetaInfo` headers copied into Rust `Vec<f32>`. Prerequisite for most of B and C |
| C2 | Motion gating (run the detector only when something moves) | **Done, optional:** `[motion] enabled = false` by default | A built-in Rust GStreamer `motiongate` element on the detect branch before `tensor_filter` compares downscaled RGB luma frames (`analysis_width`/`analysis_height`, `pixel_threshold`, `min_changed_ratio`, `hold_seconds`, `evaluation_interval_ms`). Static frames are dropped before tensor conversion/inference, the raw/display path stays live, and motion-enabled save paths use a built-in score gate/mux pairing that avoids NNStreamer stall/EOS issues on zero detection buffers. Disabled pipelines are unchanged; additive motion stats/log fields/metrics report evaluated/triggered/skipped frames. See [ADR 0016](adr/0016-motion-gating.md) |
| C3 | Object tracking and object lifecycle | **Done, optional:** `[tracking] enabled = false` by default; `iou_threshold = 0.3`, `max_age = 5`, `min_hits = 2`, `max_tracks = 64` | Deterministic Rust IoU tracker in `src/tracking.rs` fed by the C1 detection decoder/appsink (enabled even when metadata/filters/stats/index are off). Tracks per camera with monotonic IDs, tentative/confirmed/lost/ended states, best-detection tracking, deterministic greedy one-to-one matching by class/IoU, bounded capacity with dropped counts, and detection-frame aging so motion-gated skipped frames do not cause false endings. Emits ordered `DaemonEvent::TrackLifecycle` events through the existing bounded non-blocking channel plus additive stats/log fields (`tracking_active/started/ended/dropped`) and `pharus_camera_tracks_*` Prometheus series. Sidecars, index, API, and UI are unchanged; disabled tracking leaves existing behavior unchanged. See [ADR 0017](adr/0017-object-tracking.md) |
| C4 | Zones, masks, object filters | Needs C1 | Rust, applied to the decoded boxes |
| C5 | Review items and events (an "event" with a start, an end, and best frame) | Needs C3 | Application layer |
| C6 | Face recognition, license plate recognition, semantic search | Far beyond Phase 1 | Separate models and enrichment steps |

## D. Recording

| # | Item | Why later | Native hint |
|---|---|---|---|
| D1 | Continuous recording in segments | Not part of the original goal | Passthrough, not re-encoding: `rtspsrc ! depay ! parse ! splitmuxsink`, branched before the decoder. Changes the shape of the camera pipeline, so plan it as a new RFC |
| D2 | Event clips | Needs D1 and C5 | Cut from segments by time |
| D3 | Recording retention | Needs D1 | Same task as A2, extended |

## E. Application layer

| # | Item | Why later | Native hint |
|---|---|---|---|
| E1 | SQLite index of detections and files | **Done, optional:** `[index] enabled = false` by default, `path = "pharus-index.sqlite3"` | `src/index.rs` consumes `FrameSaved`/`FramePruned` events from the typed stream through a second bounded non-blocking queue into a dedicated `rusqlite` writer thread. Stores frames (camera, filename, optional raw sibling, UTC time, dimensions) and per-detection label/class/score/boxes; idempotent duplicates, persists across restarts, prunes rows with caps/retention, and works without metadata sidecars. Requires a supported Rust decoder mode and fails startup clearly on path/schema errors. See [ADR 0011](adr/0011-sqlite-index.md) |
| E2 | MQTT | Needs B3 | A consumer of the event stream |
| E3 | HTTP API | **Done, optional:** `[api] enabled = false` by default, requires `index.enabled = true`, loopback `bind = "127.0.0.1:8080"`, bounded `max_connections = 16`, `request_timeout_ms = 2000`, `default_limit = 50`, `max_limit = 200`, `serve_images = false` | Dependency-free `std::net` JSON server in `src/api.rs`: `GET /health`, `GET /frames` with camera/label/time-range filters, newest/oldest sorting, opt-in honest filtered totals (`include_total=true`), and bounded limit/offset or opaque keyset cursor pagination (`next_cursor`), `GET /frames/{id}` with detections, `GET /frames/{id}/neighbors` context reconstruction, and opt-in path-safe `GET /frames/{id}/image` and `/raw` JPEG streaming with single byte-range support validated/canonicalized under `output.root`. Read-only SQLite connections with busy timeout and WAL readers, parameterized queries, deterministic ordering, bounded workers/timeouts, strict method/route/query handling, JSON errors, and additive `pharus_api_*` Prometheus metrics; no mutation endpoints, built-in TLS, or auth. See [ADR 0012](adr/0012-http-query-api.md), [ADR 0013](adr/0013-api-images-metrics-cursors.md), and [ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md) |
| E4 | Web UI | **Done, optional:** `[api] serve_ui = false` by default, requires `api.enabled = true` (and the index), uses the existing API listener under `/ui` | Embedded Preact + TypeScript + Vite read-only app (`web/`, committed fixed-name `web/dist` embedded via `include_bytes!` in `src/ui.rs`): app shell/health/theme, frames browser with camera/label/UTC time presets+custom filters, newest/oldest sort, honest filtered totals, cursor pagination (`next_cursor` Load more, URL state), frame detail with annotated/raw toggle when enabled, detections table, client-side normalized-box SVG overlay and result-set Previous/Next with deep-link context reconstruction, latest saved-frame view (not live video) with off/2/5/10s polling, hidden pause, no overlap, and last-good-frame error handling; additive `GET /cameras` and `GET /labels` helpers; same-origin CSP/nosniff, explicit asset allowlist, no filesystem reads or external assets. See [ADR 0014](adr/0014-web-ui.md) and [ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md) |
| E5 | Home Assistant integration | Needs E2 | MQTT discovery |

E3 follow-ups completed in [ADR 0013](adr/0013-api-images-metrics-cursors.md):
opt-in safe saved-frame image/raw serving (`api.serve_images = false` by
default), API request/lifecycle metrics exposed through the existing Prometheus
endpoint, and opaque keyset cursor pagination for `GET /frames` while keeping
bounded offset paging and existing JSON fields. E4 completed in
[ADR 0014](adr/0014-web-ui.md): an embedded read-only Preact/TypeScript/Vite UI
under `/ui` (`api.serve_ui = false` by default, requires the API and index),
`/cameras` and `/labels` read-only helper endpoints, hash deep links, filters
and cursor state in the URL, frame detail with raw toggle and client-side
box overlay, and latest saved-frame polling explicitly labeled as not live
video. The UI/API follow-ups in
[ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md) add opt-in honest
filtered totals (`include_total=true`), newest/oldest sorting with a versioned
cursor, single byte-range responses for image/raw, `/frames/{id}/neighbors` for
frame-detail deep-link result-set reconstruction, and the trusted reverse-proxy
TLS/auth boundary documented in
[`docs/deployment.md`](deployment.md). The API and UI remain read-only,
loopback-default, and require the E1 index (no sidecar backfill). Remaining
limits: generated thumbnails/cache, connection reuse/pooling for higher query
volume, built-in TLS/auth (use the documented proxy boundary), numbered pages,
and server-side persisted UI state. Mutation endpoints and streaming media
remain out of scope. Future live viewing is F6: prefer native GStreamer
WebRTC components over external restreamers such as go2rtc or MediaMTX, and
design signalling/auth/TLS separately; E4 implements no live video, WebRTC,
HLS, or streaming endpoints.

## F. Platform

| # | Item | Why later | Native hint |
|---|---|---|---|
| F1 | Other detectors and accelerators (Hailo, OpenVINO, GPU) | Coral first | Another `tensor_filter` framework behind the same detector config |
| F2 | Multiple detectors and load balancing | Needs a scheduling design | Per-camera detector choice first |
| F3 | Hardware video decoding | Decode is the largest CPU cost, but it varies by machine | Platform decoder elements chosen by config |
| F4 | Automatic stream size and model introspection | Phase 1 takes sizes from config | Read caps after negotiation; parse TFLite metadata |
| F5 | Runtime add and remove of cameras, config reload | Phase 1 reads the config at startup | Easy with one pipeline per camera: start or stop a supervisor thread |
| F6 | Restreaming and live view (RTSP, WebRTC, HLS) | Not an NVR core; E4 is saved-frame polling only, not live video | Prefer native GStreamer WebRTC components for a future live view over external restreamers such as go2rtc/MediaMTX; design signalling, auth/TLS, and browser codecs separately, and add no streaming endpoints or media pipeline branches until then |
| F7 | Container image for the CPU backend | Nice for strangers | A Dockerfile with GStreamer and NNStreamer |

## G. Engineering and portfolio

| # | Item | Why later | Notes |
|---|---|---|---|
| G1 | CI running the Rust tests and the CPU integration tests | **Done:** CI runs fmt, clippy, the RTSP helper build, and `cargo test`; it installs NNStreamer from `ppa:nnstreamer/ppa`, caches the CPU model and small synthetic MP4 clips, and sets `PHARUS_TEST_REQUIRE_ALL=1` so required assets and tools fail instead of skipping. CPU inference and RTSP tests, including daemon RTSP reconnect, run in CI | Coral/EdgeTPU and YOLOv5 model tests remain exempt; Coral tests stay disabled because the runner has no device |
| G2 | Demo GIF or short video in the README | **Done:** `docs/images/demo.gif` shows annotated detection frames from a public-domain clip | Record again if the display or output changes visibly |
| G3 | Custom Rust GStreamer plugins: fair N-to-1 `roundrobin` and route-based 1-to-N `streamrouter` | Solves a problem Phase 1 does not have | Build as a generic, standalone crate with its own tests. A good showcase once Phase 1 is done |
| G4 | A TFLite-based Rust detector without NNStreamer | Last resort | Only if the shared detector cannot be made to work |
| G5 | Upstream `shared-tensor-filter-key` support for the NNStreamer EdgeTPU subplugin | Needed only if independent pipelines cannot share the Coral | Implemented and reviewed on the local branch; submit it upstream when asked. See [the contribution note](contributions/nnstreamer-shared-edgetpu.md) |
