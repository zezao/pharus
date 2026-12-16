# Pharus

Pharus is a small Rust daemon that watches video sources, detects objects on a
shared Coral EdgeTPU, and saves the frames that contain a detection to disk.
GStreamer and NNStreamer do all the media work. Rust reads the config, builds
the pipelines, keeps them alive, and summarizes per-camera statistics from
native element counters.

It is inspired by Frigate's video pipeline, but it does not try to match
Frigate's features. Everything beyond saving detection frames is listed in the
[roadmap](docs/roadmap.md).

The only Latin name in the project is **Pharus**. Everything else uses
descriptive English names.

## Status

Phase 1 is implemented and hardware-validated on the USB Coral. The Rust daemon
builds one NNStreamer pipeline per camera in one process, shares one EdgeTPU
model through the patched `shared-tensor-filter-key` subplugin, and saves
annotated detection frames with counter or UTC timestamp names. Optional
`output.metadata = true` adds a JSON sidecar next to each saved JPEG with
labels/classes, scores, boxes, and UTC time. Optional
`output.label_filter = ["person", "car"]` keeps only frames whose decoded
detections contain an allowed label. Optional `output.raw_frames = true` saves
an unannotated `<stem>_raw.jpg` alongside each annotated frame. Per-camera
statistics are logged periodically and on stop, covering frames in, dropped,
saved/rejected, detections, inference latency, queue depth, and pruned frames.
An optional Prometheus-style `GET /metrics` endpoint exposes those counters plus
camera health and event-channel drop accounting; it is disabled by default. An
optional `[index] enabled = true` SQLite index records saved frames, optional
raw siblings, and decoded detections from the typed event stream, also disabled
by default. An optional read-only HTTP query API (`[api] enabled = true`, which
requires the index) serves health/status, filtered sorted frame listings with
optional honest totals and bounded offset or opaque cursor paging, frame
details with detections, and detail neighbor context as JSON on loopback by
default. Optional `api.serve_images = true` adds path-safe
`/frames/{id}/image` and `/frames/{id}/raw` JPEG serving with single byte-range
support, and API request/lifecycle metrics are exposed as additive
`pharus_api_*` series on the existing Prometheus endpoint. Optional
`api.serve_ui = true` serves an embedded read-only web UI under `/ui` with
`/cameras` and `/labels` helpers, sorted/totalled saved-frame browsing/detail
with deep-link context, and latest saved-frame polling (not live video). Optional `[motion] enabled = true` adds motion gating: a built-in Rust
GStreamer element compares downscaled RGB luma frames before `tensor_filter`
and drops static frames so the detector is not invoked, while the raw/display
path stays live. Motion gating is disabled by default and leaves existing
pipelines, logs, and metrics unchanged. Optional `[tracking] enabled = true`
adds deterministic per-camera object tracking over the decoded detections:
stable monotonic track IDs, tentative/confirmed/lost/ended lifecycle events on
the existing bounded typed event stream, and additive tracking stats/log
fields/Prometheus metrics. Tracking is disabled by default and leaves
pipelines, output, sidecars, index, API, and UI unchanged. The CPU backend
remains available, and the single-pipeline fallback remains documented.

![Pharus saving annotated detection frames](docs/demo.gif)

The final Coral validation on 2026-12-12 and the CPU comparison on 2026-12-13
recorded:

| Check | Result |
|---|---|
| 1, 2, and 4 pipelines at 5 fps on one Coral | Pass. 100% of frames inferred; 4-pipeline median 18.4 ms, p95 35.7 ms, RSS 207.8 MiB |
| CPU backend, 1, 2, and 4 pipelines at 5 fps | 100% at 1 and 2 pipelines; about 62.5% at 4. 4-pipeline median 318.3 ms, RSS 225.8 MiB |
| Two RTSP cameras for one hour | Pass. 7195 and 7183 frames at 2 fps; RSS 171.5 MiB; no restarts or errors. See [Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md#sustained-two-camera-run-2026-12-12) |

[Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md) has the method
and full tables. [ADR 0001](docs/adr/0001-one-pipeline-per-camera.md) records
the topology decision. The display now defaults to one tiled window across
cameras, and optional per-camera file caps and age retention are available.

## Quick start

The [setup guide](docs/setup.md) covers Debian/Ubuntu, Rust, GStreamer,
NNStreamer, the Coral runtime, and WSL2. The demo models, labels, and videos
are local assets; [`samples/README.md`](samples/README.md) lists the expected
names and licensing. Every TOML section, option, default, and validation bound
is listed in the [configuration reference](docs/configuration.md).

CPU backend on a file, no camera or Coral:

```bash
cp config/pharus.demo-cpu.example.toml config/pharus.toml
$EDITOR config/pharus.toml
cargo run --release -- config/pharus.toml
```

Coral backend on the RTSP loopback demo, two terminals:

```bash
scripts/build-rtsp-test-launch
# terminal 1
cargo run --release --bin pharus-rtsp-server -- config/pharus.coral-rtsp-demo.example.toml
# terminal 2
cargo run --release -- config/pharus.coral-rtsp-demo.example.toml
```

## What Phase 1 does

```
RTSP camera or video file
   ─► decode ─► rate limit ─► detect (shared Coral, or CPU)
   ─► frame passes the native score gate and, when configured, an allowed
      label filter?
          yes ─► draw boxes ─► JPEG ─► detections/<camera-id>/frame00000001.jpg
                                      or frame_20261213T161845.123456789Z.jpg
                                      + matching .json sidecar when metadata = true
                                      + frame..._raw.jpg sibling when raw_frames = true
```

- Primary topology: one pipeline per camera, so a failing camera reconnects
  without touching the others. Spike 0001 passed; the single-pipeline fallback
  remains documented.
- One Coral device shared by all cameras. USB by default, PCI as an option, and
  a CPU backend so anyone can run it without hardware. The patched EdgeTPU
  subplugin also shares one model interpreter per `shared-tensor-filter-key`.
- Native NNStreamer components for detection, box drawing, gating, and saving.
- The display branch runs at the source frame rate. Detection and saved JPEGs
  stay at `detect_fps` through separate `videorate` elements.
- Display defaults to one tiled window for all cameras. Set
  `output.display_mode = "windows"` to keep one sink window per camera.
- Saved names default to counters (`frame%08d.jpg`). Set
  `output.naming = "timestamp"` for UTC names such as
  `frame_20261213T161845.123456789Z.jpg`; the supervisor renames completed
  `multifilesink` files and adds a suffix instead of overwriting.
- Optional `output.metadata = true` writes `<jpeg-stem>.json` next to each
  saved JPEG in both naming modes. It contains `camera_id`, `filename`, a UTC
  `timestamp` with nanoseconds, image `width`/`height`, and `detections` with
  `label`, `class_id`, `score`, pixel `box`, and `normalized_box`. Detection
  tensors are read through an `appsink` branch and decoded in Rust (SSD and
  YOLO modes); the native pipeline still draws boxes, gates, encodes, and
  writes the JPEG. The default is `false`, so output is unchanged unless it is
  enabled.
- Optional `output.label_filter = ["person", "car"]` saves only frames whose
  decoded detections include one of the listed labels. It uses the same Rust
  decoder/appsink path as metadata and the same supported decoder modes; unknown
  labels or unsupported modes fail at startup. The native score gate, drawing,
  encoding, and saving remain in place. Filtered modes write
  `frame_pendingNNNNNNNN.jpg` staging files; the supervisor renames matching
  frames to collision-safe counter or timestamp names and removes rejected
  pending files, so rejected frames do not consume counter numbers or write
  sidecars. The filter is frame-level: all detections above the threshold stay
  drawn and listed in any metadata sidecar.
- Frames with no decoded detections are discarded instead of saved when a
  Rust detection decoder is active (for example with default supervision stats,
  metadata, label filters, indexing, or tracking). Non-gated detector modes
  such as YOLO use the same `frame_pending` staging path as label filters, so
  empty frames do not consume counter numbers or write sidecars, index rows, or
  saved-frame events; SSD models already drop them with the native score gate.
- Optional `output.raw_frames = true` also saves an unannotated sibling
  `<stem>_raw.jpg` next to each annotated frame (`frame00000001_raw.jpg` or
  `frame_...Z_raw.jpg`). The raw branch comes from the source before the overlay
  and shares the native score gate, save rate/cooldown, label filter, and
  annotated/raw pairing through `tensor_mux`/`tensor_demux`. Raw modes stage both
  files as pending and the supervisor renames or discards the pair together, so
  names and collision suffixes match. With `output.metadata = true`, raw JPEGs
  also get matching `_raw.json` sidecars; caps and retention count annotated/raw
  pairs as one frame and delete both with their sidecars. The default is
  `false`, so existing output is unchanged.
- Optional `output.max_files_per_camera` and `output.retention_days` limit disk
  use across restarts and both naming styles. Pruning removes matching `.json`
  sidecars with their frames; caps still count frames. `output.cooldown_seconds`
  keeps a minimum gap between saved frames. All three default to unlimited or
  zero.
- Per-camera statistics are logged every `supervision.stats_interval_seconds`
  (default 60) and once when a pipeline stops or restarts, without per-frame
  logs. A line looks like:

  ```text
  pharus[cam0]: stats: frames_in=120 frames_out=10 dropped=110 detect_dropped=108 save_dropped=2 saved=8 rejected=0 detections=15 latency_ms=18.400 queue_max=3 pruned=0
  ```

  Frames in/out and rate drops come from the detection `videorate`; save-branch
  drops come from the save `videorate`; queue depth is sampled from the queues;
  inference latency is NNStreamer's `tensor_filter` average over the recent 10
  inferences (`latency=1`). Saved/rejected frames and detections are counted by
  the camera supervisor, reusing the detection `appsink` decoder when the
  detector decoder mode is supported; sidecars are still written only when
  `output.metadata = true`. Counters are cumulative since the camera supervisor
  started and survive pipeline restarts; per-run native baselines reset on
  restart. `stats_interval_seconds = 0` disables stats logging and its extra
  detection branch; enabling metrics keeps logs off but turns on the stats
  collection hooks needed for the endpoint. Detection counts are `n/a` for
  decoder modes without a Rust decoder. `dropped` is detect-rate drops plus save-rate/cooldown drops plus
  label-filter rejections; score-gated frames have no native counter and are
  not in `dropped`. Saved frames count annotated/raw pairs once, and `pruned`
  counts files removed by caps or retention without reducing `saved`.
- Optional motion gating: set `[motion] enabled = true` (default `false`) to
  run the detector only when the scene moves. A built-in Rust `motiongate`
  element sits on the detection branch after `videorate` and before
  `tensor_converter`/`tensor_filter`; it downsamples RGB frames to
  `analysis_width` x `analysis_height` luma, compares consecutive frames using
  `pixel_threshold` and `min_changed_ratio`, and drops skipped buffers so
  `tensor_filter` is not invoked. `hold_seconds` (default 2.0) keeps the
  detector active briefly after the last motion to avoid churn and cover slow
  motion; `evaluation_interval_ms` (default 0 = every detection-rate frame)
  optionally reduces diff work. The first frame, dimension/format/caps changes,
  and seek/discontinuity reset the baseline deterministically; scene changes
  trigger once. The raw/display/video branch stays live, and skipped frames
  produce no detector frames, sidecars, metadata, index rows, or saved-frame
  events. Motion-enabled score gating and raw/annotated pairing use built-in
  `scoregate`/`tensor_mux` paths that stay EOS/liveness-safe when no detection
  buffers are produced; when motion triggers, the score gate, overlay,
  metadata, label filters, raw pairing, naming/cooldowns, caps/retention,
  stats/events, and index behave as before. Additive stats log fields
  (`motion_evaluated`, `motion_triggered`, `motion_skipped`) and
  `pharus_camera_motion_*_total` metrics appear only when motion gating is
  enabled. Analysis is global to the daemon; very small objects below the
  analysis grid or low-contrast motion may not trigger, and lighting/scene
  changes do. See [ADR 0016](docs/adr/0016-motion-gating.md).
- Optional object tracking: set `[tracking] enabled = true` (default `false`)
  to correlate decoded detections over time per camera. The dependency-free
  Rust tracker uses deterministic greedy one-to-one matching by class ID and
  normalized box IoU (`iou_threshold = 0.3`), requires `min_hits = 2` matched
  detection frames to confirm a track, tolerates `max_age = 5` consecutive
  missed detection frames before ending it, and bounds active tracks with
  `max_tracks = 64` (unmatched detections at the cap increment `dropped`).
  Tracks have stable monotonic IDs across pipeline restarts/loop seeks and
  emit ordered `TrackLifecycle` typed events (`Started`, `Updated`,
  `Confirmed`, `Lost`, `Ended` with timeout/unconfirmed/reset/stopped reasons)
  carrying the latest and highest-score (best) detections. Tracking enables
  the detection `appsink`/collector even when metadata, filters, stats, and
  indexing are off, and unsupported detector decoder modes fail at startup.
  Aging is measured in processed detection frames, so motion-gated skipped
  frames do not cause false endings; a static period can keep a track active
  until the next detection frame or stop. Additive stats fields
  (`tracking_active`, `tracking_started`, `tracking_ended`, `tracking_dropped`)
  and `pharus_camera_tracks_*` Prometheus series appear only when tracking is
  enabled. Sidecars, SQLite index schema/rows, API, and UI are unchanged, and
  disabled tracking leaves existing pipelines/logs/metrics/events unchanged.
  See [ADR 0017](docs/adr/0017-object-tracking.md).
- Typed daemon events (camera lifecycle, saved/rejected frames, detections,
  stats updates/summaries, track lifecycle, and errors) are published through a bounded
  non-blocking `std::sync::mpsc::sync_channel` (`src/events.rs`). Producers use
  `try_send`; a full queue or disconnected consumer increments explicit drop
  counters instead of blocking or growing without bound. A consumer thread
  updates the in-memory metrics state in order and drains queued events on
  shutdown.
- Optional metrics endpoint: set `[metrics] enabled = true` to serve Prometheus
  text format at `GET /metrics` on `bind` (default `127.0.0.1:9100`, loopback
  only). It exposes per-camera B2 counters, `pharus_camera_up`,
  `pharus_camera_restarts_total`, `pharus_camera_errors_total`, process
  start/uptime/RSS/build info, `pharus_metrics_requests_total`, and event
  published/drop counters. `event_queue_capacity` defaults to 256. Metrics are
  off by default; no socket is bound unless enabled, and an explicitly enabled
  listener fails startup clearly if it cannot bind. Enabling metrics collects
  B2 samples about once per second; it does not change saved files, names,
  sidecars, filters, raw pairing, cooldowns, caps, or retention. Counters are
  cumulative since each camera supervisor started and survive pipeline restarts;
  a daemon restart resets them. Enabling metrics with
  `stats_interval_seconds = 0` keeps logs disabled but enables the stats
  collection hooks needed for metrics. The setup guide includes an optional
  Docker Compose stack with Prometheus and Grafana (with a provisioned Pharus
  dashboard). See [ADR 0010](docs/adr/0010-events-and-metrics.md).
- Optional SQLite index: set `[index] enabled = true` to persist saved frames
  and decoded detections in SQLite (`path` defaults to
  `pharus-index.sqlite3`). The event consumer forwards `FrameSaved` and
  `FramePruned` events through a second bounded non-blocking queue to a
  dedicated writer thread; camera supervisors never touch SQLite. Frames are
  stored with camera ID, filename, optional raw sibling, UTC timestamp,
  dimensions, and per-detection label/class/score/boxes, keyed uniquely by
  camera and filename so restarts are idempotent. Indexing does not require or
  write metadata sidecars, works with `stats_interval_seconds = 0`, and removes
  rows when caps/retention prune frames (native `max-files` is omitted while
  indexing so pruning emits events). The index is off by default; enabling it
  requires a supported Rust detector decoder mode and fails startup clearly on
  an unusable path or schema. See [ADR 0011](docs/adr/0011-sqlite-index.md).
- Optional read-only HTTP query API: set `[api] enabled = true` (requires
  `[index] enabled = true`) to serve JSON over the SQLite index at `bind`
  (default `127.0.0.1:8080`, loopback only). `GET /health` returns index
  status/version and frame/detection counts; `GET /frames` lists frame
  summaries with optional `camera`, `label`, `from_unix_ns`, `to_unix_ns`,
  `limit`, `sort=newest|oldest` (newest first by default), opt-in
  `include_total=true` filtered totals, and bounded `offset` or opaque
  `cursor` paging (mutually exclusive; `next_cursor` is nullable);
  `GET /frames/{id}` returns one frame with its detections, and
  `GET /frames/{id}/neighbors` reconstructs filtered previous/next detail
  context. Optional `api.serve_images = true` (default `false`) adds
  `GET /frames/{id}/image` for the indexed annotated JPEG and
  `GET /frames/{id}/raw` for its indexed raw sibling, including single
  HTTP byte-range responses (`206`/`416`) with `Accept-Ranges` and nosniff;
  paths come from the SQLite row, filenames/camera IDs are validated, symlink
  escapes and sidecars are rejected via canonicalization under `output.root`,
  and files stream in bounded chunks with timeout/shutdown checks. API queries use separate
  read-only SQLite connections with busy timeouts and concurrent WAL readers,
  parameterized queries, deterministic ordering, bounded pages
  (`default_limit = 50`, `max_limit = 200`), bounded concurrent connections
  (`max_connections = 16`), request timeouts (`request_timeout_ms = 2000`),
  and JSON errors. Unknown routes return 404, non-GET methods return 405,
  invalid queries return 400, oversized headers return 431, slow clients are
  isolated on their own worker, and an unusable output root fails startup when
  image serving is enabled. API requests also feed additive fixed-label
  `pharus_api_*` Prometheus series (request/route/status counters, active
  connections, connection rejections, query/internal errors, and duration
  summary) exposed only by the existing `/metrics` endpoint when enabled.
  There are no mutation endpoints and no sidecar serving; the API has no
  built-in TLS or auth, so keep the default loopback bind or follow the
  trusted reverse-proxy/TLS/auth deployment guide. The API and image serving
  are off by default and do not change media pipelines or camera supervision.
  See [ADR 0012](docs/adr/0012-http-query-api.md),
  [ADR 0013](docs/adr/0013-api-images-metrics-cursors.md),
  [ADR 0015](docs/adr/0015-api-ui-follow-ups-and-proxy-boundary.md), and
  [docs/deployment.md](docs/deployment.md).
- Optional embedded web UI: set `api.serve_ui = true` (default `false`,
  requires `api.enabled = true` and the SQLite index) to serve a read-only
  Preact + TypeScript + Vite app from the existing API listener at `/ui`
  (`http://127.0.0.1:8080/ui/`). The production assets are committed under
  `web/dist` and embedded in the binary through an explicit allowlist, so
  `cargo build` needs no Node; `npm --prefix web ci && npm --prefix web run
  build` rebuilds them. The UI is a dark-first Operations Console shell with
  the Bounding-Box Beacon mark, `/health` status/version/totals, and a
  persisted light/dark theme using system fonts and inline SVG icons. It has a
  frames browser with camera/label/UTC time presets or custom UTC inputs,
  newest/oldest sorting, honest filtered totals, cursor `next_cursor` Load more
  pagination and Back to newest (filters/sort/cursor kept in the hash URL),
  responsive cards with camera/RAW badges and skeleton/empty/error/
  image-unavailable states; frame detail with a 68/32 split, annotated/raw
  toggle, metadata, compact detections table, class-dot and class-colored
  client-side normalized-box overlay for raw images with label+score chips
  (annotated images already have the pipeline-drawn boxes), and
  Previous/Next plus `[`/`]` navigation in the loaded result set with
  deep-link result-set reconstruction via `/frames/{id}/neighbors`; and a
  latest saved-frame view explicitly labeled as the newest saved frame, not
  live video (off/2/5/10 s auto-refresh, manual refresh, hidden-tab pause, no
  overlapping requests, last-good-frame on transient errors). Latest polls
  `/frames?limit=1` and fetches `GET /frames/{id}` detail when the newest frame
  id changes to populate detected objects (the annotated JPEG already carries
  the box overlay), plus a read-only Configuration page showing the effective
  startup settings from `GET /config`. Additive read-only helpers
  `GET /cameras` and `GET /labels` support the filters. Disabled `/ui` routes return 404 without
  filesystem or index access; enabled routes serve only the embedded allowlist
  with strict GET/no-query handling, same-origin CSP
  (`default-src 'self'; img-src 'self'; script-src 'self'; style-src 'self'`),
  and `X-Content-Type-Options: nosniff`. There are no external CDN, fonts, or
  assets, no sidecar/arbitrary-file exposure, no live streaming/WebRTC, and no
  built-in TLS/auth; keep the loopback default or use a trusted authenticated
  proxy. Native GStreamer WebRTC live viewing is a deferred future direction
  (roadmap F6), preferred over external restreamers such as go2rtc. See
  [ADR 0014](docs/adr/0014-web-ui.md) and
  [ADR 0015](docs/adr/0015-api-ui-follow-ups-and-proxy-boundary.md).

## Frame flow through the application

Solid arrows are always present; dashed arrows are optional or enabled by
configuration. When motion gating is disabled (the default), the `motiongate`
branch is absent and the save path keeps the original native
`tensor_if`/`tensor_demux` (or direct save) behavior.

### Per-camera media pipeline

```mermaid
flowchart LR
    SRC["uridecodebin3<br/>RTSP camera or video file"] --> PACE["identity sync=true<br/>file:// pacing"]
    PACE --> SRCQ["queue (leaky)"] --> NORMALIZE["videoconvert + videoscale<br/>camera width x height, RGB"] --> RAWTEE["tee raw"]

    RAWTEE --> VIDQ["queue (leaky)"] --> COMP0["compositor sink_0<br/>raw video"]

    RAWTEE --> DETQ["queue (leaky)"] --> RATE["videorate name=rate<br/>detect_fps"] --> MOTION{"motion.enabled?"}
    MOTION -->|"yes"| MGATE["motiongate<br/>downscale to luma, frame diff, hold"]
    MGATE -->|"skipped: no motion"| DROP["drop buffer before<br/>tensor_converter and tensor_filter"]
    MGATE -->|"triggered"| DETSCALE
    MOTION -->|"no: default"| DETSCALE["videoscale<br/>detector input RGB"]
    DETSCALE --> TCONV["tensor_converter"] --> TFILTER["tensor_filter<br/>shared Coral or CPU"] --> DETTEE["tee det"]

    DETTEE --> OVQ["queue (leaky)"] --> OVDEC["tensor_decoder<br/>mode=bounding_boxes"] --> OVQ2["queue (leaky)"] --> COMP1["compositor sink_1<br/>box overlay"]

    COMP0 --> COMP["compositor name=comp<br/>raw plus overlay, latency"]
    COMP1 --> COMP
    COMP --> VIEWQ["queue (leaky) -> videoconvert"] --> VIEWTEE{"display enabled?"}
    VIEWTEE -->|"yes: tee view"| DISPQ["queue (leaky) -> videoconvert"] --> DISPSINK["display sink<br/>intervideosink or per-camera sink"]
    VIEWTEE -->|"save path"| SAVERATE["queue (leaky) -> videorate name=save_rate<br/>cooldown_seconds or detect_fps"] --> ANNTO["tensor_converter<br/>annotated frame tensor"]

    RAWTEE -.->|"raw_frames = true"| RAWSAVE["queue (leaky) -> videorate name=save_rate_raw<br/>-> tensor_converter<br/>raw frame tensor"]

    DETTEE -.->|"optional detection branch<br/>(metadata, filters, stats, index, tracking)"| APPSINK["queue (leaky) -> appsink name=metadata_sink<br/>Rust tensor decode and PTS queue"]
    APPSINK -.-> META["metrics detection counts, metadata,<br/>label-filter decisions, index detections,<br/>optional tracker lifecycle events"]

    ANNTO --> PAIR["save score gate + tensor pairing<br/>motion on: tensor_mux + optional scoregate<br/>motion off: native tensor_if/tensor_demux or direct save"]
    DETTEE -->|"detector tensors"| PAIR
    RAWSAVE -.->|"raw frame tensor"| PAIR

    PAIR --> DIRECT["tensor_decoder mode=direct_video"] --> JPEG["videoconvert -> jpegenc"] --> MFS["multifilesink<br/>counter name or frame_pending staging"]
```

### Supervisor, output, and application handoff

```mermaid
flowchart LR
    MFS["multifilesink writes JPEG<br/>and posts GstMultiFileSink message<br/>filename, index, PTS"] --> SUP["camera supervisor bus loop<br/>SavedFrameHandler + MetadataCollector"]
    APPSINK["optional metadata appsink<br/>decoded detections keyed by PTS"] -.-> SUP

    SUP --> PAIRFRAME["pair annotated/raw by PTS<br/>if raw_frames = true"]
    PAIRFRAME --> LABEL{"label_filter<br/>matches?"}
    LABEL -->|"no"| DISCARD["delete staging files<br/>emit FrameRejected"]
    LABEL -->|"yes or no filter"| RENAME["rename to final counter or UTC timestamp<br/>collision-safe suffix, pairs moved together"]
    RENAME --> SIDECAR["if metadata = true<br/>write JSON sidecar for annotated/raw"]
    SIDECAR --> SAVED["emit FrameSaved<br/>filenames, time, dimensions, detections"]

    SAVED --> EVENTS["typed DaemonEvent channel<br/>bounded, non-blocking try_send"]
    DISCARD --> EVENTS
    PRUNE["caps / retention pruning"] --> PRUNED["emit FramePruned"] --> EVENTS
    STATS["periodic and final stats samples"] --> EVENTS

    EVENTS --> METRICS["MetricsStore and stats logs<br/>optional GET /metrics"]
    EVENTS --> INDEX["optional SQLite index writer"]
    INDEX --> API["optional read-only HTTP API<br/>/frames, detail, neighbors, images"]
    API -.-> UI["optional embedded web UI under /ui"]
```

## How motion gating works

Optional `[motion]` gating answers one question before inference: **did the
scene visibly change since the previous analyzed frame?** It uses downscaled
luma frame differencing.

### Why luma?

- **Motion is primarily a brightness/structure change.** Moving objects change
  edges and regions in the image; comparing brightness catches most movement
  without comparing three color channels.
- **It is about 3x less data and work.** RGB needs three bytes and three
  comparisons per pixel; luma needs one byte and one comparison. A default
  `64x48` analysis frame is only 3,072 bytes.
- **It is noise-resistant.** Video codecs store luma separately from chroma
  and often subsample/noisy chroma; luma differencing avoids many color
  compression artifacts.
- **It does not degrade the detector.** The analysis luma frame is a temporary
  downscaled copy; the original RGB frame is still passed unchanged to
  `tensor_filter` when motion triggers.
- **Tradeoff:** two different colors with identical brightness can look
  unchanged, and brightness-only changes (for example lights switching on) do
  trigger motion.

Pharus computes integer luma from sampled RGB pixels with BT.601-style
weights: `(77*R + 150*G + 29*B + 128) >> 8` (green contributes most, blue
least).

### Decision logic

1. **Rate limit and downscale.** Motion runs on the detection branch after
   `videorate` (`detect_fps`) and before `tensor_converter`/`tensor_filter`.
   Each RGB frame is center-sampled into an
   `analysis_width x analysis_height` luma image (default `64x48`). This cuts
   work from roughly 921,000 pixels at 1280x720 to 3,072, and suppresses tiny
   sensor/compression flicker. The tradeoff is spatial sensitivity: objects
   smaller than the sampling grid may be missed.
2. **Keep a baseline.** The first frame has nothing to compare against, so it
   becomes the baseline and is dropped without running the detector. That is
   why a static clip does not save frame 1.
3. **Per-pixel threshold.** Each pixel counts as changed when
   `abs(current_luma - previous_luma) >= pixel_threshold` (default `25`,
   range `1..=255`). This ignores small noise; lower values are more sensitive,
   higher values are more tolerant.
4. **Minimum changed area.** A single noisy pixel must not trigger the
   detector. Pharus counts changed pixels and requires at least
   `max(1, ceil(min_changed_ratio * total_pixels))`. With defaults
   `64x48` and `0.02`, that is `ceil(0.02 * 3072) = 62` changed pixels.
5. **Trigger or drop.** If enough pixels changed, the original RGB frame passes
   through unchanged and the detector runs normally. Otherwise the buffer is
   dropped with GStreamer's dropped-buffer flow return, so
   `tensor_converter` and `tensor_filter` never see it.
6. **Update the baseline.** The current luma frame becomes the new baseline.
   Motion is therefore detected against the previous analyzed frame, not a
   permanent background: a scene change triggers once, then the new scene
   becomes the baseline.
7. **Hold time (hysteresis).** After a motion trigger, Pharus records the
   buffer PTS and keeps forwarding frames while
   `current_pts - last_motion_pts <= hold_seconds` (default `2.0`). This bridges
   short gaps in slow motion and avoids rapid detector start/stop churn. Set
   `hold_seconds = 0` for strict per-frame gating.
8. **Optional evaluation interval.** With `evaluation_interval_ms > 0`, the
   diff only runs when PTS time since the last evaluation reaches the interval;
   between evaluations the diff is skipped and the current hold state is reused.
   Default `0` evaluates every detection-rate frame. Large intervals save diff
   work but can delay detecting brief events.
9. **Deterministic resets.** The baseline resets and the current frame is
   skipped on the first frame, dimension/caps/format changes, a seek or
   discontinuity flag, and backwards PTS rewinds (for example after a loop or
   restart). This prevents stale comparisons or stuck hold state.

```text
detection-rate RGB frame
  -> downscale to luma (analysis_width x analysis_height)
  -> first frame / caps change / seek? yes -> store baseline, drop
  -> evaluation interval not reached? yes -> reuse hold state
  -> diff vs previous baseline, changed if abs_diff >= pixel_threshold
  -> changed area >= min_changed_ratio? yes -> motion, update last_motion_pts
  -> motion or within hold_seconds?
       yes -> pass original RGB buffer to tensor_filter
       no  -> drop buffer before tensor_filter
```

`motion_evaluated` counts inspected frames, `motion_triggered` counts frames
forwarded to the detector (including held frames and the held window), and
`motion_skipped` counts dropped frames including the first baseline frame. On
a static source, `motion_triggered=0` and `latency_ms=n/a` show that
`tensor_filter` was not invoked. See
[ADR 0016](docs/adr/0016-motion-gating.md) for implementation and liveness
details.

## Layout

```
Cargo.toml
src/
  lib.rs          # public API for the daemon and tests
  main.rs         # startup, detector preflight, signal handling
  config.rs       # TOML config and validation
  model.rs        # TFLite inspection and detector resolution
  pipeline.rs     # renders the template, start index, and frame pruning
  motion.rs       # optional motion diff logic and built-in motiongate GStreamer element
  score_gate.rs   # built-in scoregate GStreamer element for motion-enabled save paths
  camera.rs       # one supervisor thread per camera
  metadata.rs     # optional sidecar decoding, label filters, PTS pairing, JSON writing
  stats.rs        # per-camera counters, snapshots, restart deltas, log formatting
  events.rs       # typed daemon events, bounded non-blocking channel, consumer
  tracking.rs     # deterministic per-camera IoU object tracker and lifecycle types
  metrics.rs      # Prometheus text formatting, metrics store, HTTP endpoint
  index.rs        # optional SQLite index, event forwarding, bounded writer, read-only queries
  api.rs          # optional read-only JSON/image/UI HTTP API over the SQLite index
  ui.rs           # explicit embedded allowlist for web/dist UI assets
  display.rs      # one tiled display pipeline over inter-video channels
  bin/
    pharus_rtsp_server.rs  # looping RTSP demo server for local videos
web/              # Preact + TypeScript + Vite UI source, tests, and committed dist
tests/            # CPU, Coral, RTSP, display, compositor, and lifecycle tests
tools/rtsp-test-launch/ # vendored gst-rtsp-server test-launch source
spikes/shared-detector/ # contention harness used by Spike 0001
scripts/          # coral-usbip, RTSP helper, and test-asset preparation
docker/           # Prometheus and Grafana provisioning and dashboard
docker-compose.observability.yml # optional local metrics stack
config/
  pharus.coral-usb.example.toml
  pharus.coral-rtsp-demo.example.toml
  pharus.demo-cpu.example.toml
  pharus.rtsp-demo.example.toml
  pharus.yolov5.example.toml
samples/          # local-asset instructions and expected layout
docs/
  configuration.md # complete TOML configuration reference
  setup.md        # Ubuntu/Debian, Coral, NNStreamer, RTSP demo
  deployment.md   # trusted reverse-proxy TLS/auth boundary
  roadmap.md
  rfc/
  adr/
  spikes/
  contributions/
```

## RTSP demo server

`pharus-rtsp-server` serves the cameras of a Pharus TOML as local RTSP streams,
so the live path can be exercised without a camera. A camera with an
`rtsp://` URI is served at that URI; its `video` field names the local file. A
`file://` camera is served starting at `[rtsp_server].base_port` (incremented
per camera) with its ID as the mount. Videos loop by default.

Build the small `gst-rtsp-server` helper once, then start the streams:

```bash
scripts/build-rtsp-test-launch
cargo run --release --bin pharus-rtsp-server -- config/pharus.rtsp-demo.example.toml
```

Keep that command running and use the same TOML with the daemon in another
terminal:

```bash
cargo run --release -- --display config/pharus.rtsp-demo.example.toml
```

The tool probes every stream before reporting it. If one source cannot be
served, it exits non-zero and stops the streams it already started. The build
helper uses a system `gstreamer-rtsp-server` when available, otherwise it
extracts the Ubuntu packages into `target/rtsp-tools`.

## Documentation

- [Configuration Reference](docs/configuration.md)
- [Setup Guide: Ubuntu and Debian](docs/setup.md)
- [RFC 0001: Pharus Phase 1, Detection Frames](docs/rfc/0001-phase1-detection-frames.md)
- [ADR 0001: One Pipeline per Camera with a Shared Detector](docs/adr/0001-one-pipeline-per-camera.md)
- [ADR 0002: Native NNStreamer Components](docs/adr/0002-native-nnstreamer-components.md)
- [ADR 0003: A Thin Rust Supervisor](docs/adr/0003-thin-rust-supervisor.md)
- [ADR 0004: Detector Backends and Hardware](docs/adr/0004-detector-backends-and-hardware.md)
- [ADR 0005: Saved-Frame Output](docs/adr/0005-saved-frame-output.md)
- [ADR 0006: Structured Detection Metadata](docs/adr/0006-structured-detection-metadata.md)
- [ADR 0007: Label Filters](docs/adr/0007-label-filters.md)
- [ADR 0008: Raw Frames](docs/adr/0008-raw-frames.md)
- [ADR 0009: Per-Camera Statistics](docs/adr/0009-camera-statistics.md)
- [ADR 0010: Structured Events and a Prometheus Metrics Endpoint](docs/adr/0010-events-and-metrics.md)
- [ADR 0011: Optional SQLite Index](docs/adr/0011-sqlite-index.md)
- [ADR 0012: Read-Only HTTP Query API](docs/adr/0012-http-query-api.md)
- [ADR 0013: API Image Serving, API Metrics, and Cursor Pagination](docs/adr/0013-api-images-metrics-cursors.md)
- [ADR 0014: Embedded Read-Only Web UI](docs/adr/0014-web-ui.md)
- [ADR 0015: API/UI Follow-ups, Range Responses, and the Reverse-Proxy Boundary](docs/adr/0015-api-ui-follow-ups-and-proxy-boundary.md)
- [ADR 0016: Optional Motion Gating](docs/adr/0016-motion-gating.md)
- [ADR 0017: Object Tracking and Object Lifecycle](docs/adr/0017-object-tracking.md)
- [Deployment Behind a Trusted Reverse Proxy](docs/deployment.md)
- [Spike 0001: Shared Inference on the USB Coral](docs/spikes/0001-shared-inference-on-usb-coral.md)
- [Upstream Contribution: Shared EdgeTPU Models](docs/contributions/nnstreamer-shared-edgetpu.md)
- [Demo assets and licenses](samples/README.md)
- [Roadmap: Possible Later](docs/roadmap.md)

## Target environment

- GStreamer 1.20 or newer. The target was validated with GStreamer 1.28.2.
- `gstreamer1.0-plugins-bad` for the `inter` plugin used by the default tiled
  display. Without it, use `display_mode = "windows"`.
- NNStreamer with the `tensor_filter` subplugins you use:
  - `edgetpu` for the Coral, built from the shared-model branch until the patch
    is upstream;
  - `tensorflow-lite` for the CPU backend.
- `libedgetpu` and a udev rule for the USB Coral. The target used
  `16.0tf2.19.1-1` (standard).
- A Rust toolchain. The target used Rust 1.100.1 through asdf.
- GStreamer development packages and `pkg-config`.
- On WSL2, `usbipd-win` and [`scripts/coral-usbip`](scripts/coral-usbip).

Package names and versions are in the [setup guide](docs/setup.md).

## Known limitations

- Motion gating is opt-in and global to the daemon (`[motion] enabled = true`).
  It uses a built-in Rust luma frame-difference element before `tensor_filter`
  and reports additive motion counters in stats logs and Prometheus metrics
  when enabled. The first frame after start/seek/caps change is a skipped
  baseline; very small objects below the analysis grid, low-contrast motion,
  or global lighting changes can be missed or trigger as expected for the
  configured `analysis_width`/`analysis_height`, `pixel_threshold`, and
  `min_changed_ratio`. Per-camera overrides are not implemented. Motion-enabled
  save paths replace NNStreamer `tensor_if`/`tensor_demux` with built-in
  `scoregate`/`tensor_mux` pairing to stay live when no detection frames are
  produced. See [ADR 0016](docs/adr/0016-motion-gating.md).
- Object tracking is opt-in and global to the daemon (`[tracking] enabled =
  true`). It is a deterministic IoU-only tracker with no velocity prediction or
  appearance model: fast motion below `iou_threshold` starts a new track,
  same-class crossing/full-overlap boxes can swap IDs, and duplicate
  overlapping detections are not merged (extras create tracks or count as
  `dropped` at `max_tracks`). Aging uses processed detection frames, so a
  motion-gated static period can keep a lost track active until a later
  detection frame or pipeline stop. Track IDs and lifecycle history are not
  persisted across daemon restarts, but IDs stay monotonic across pipeline
  restarts and loop seeks within a supervisor. Lifecycle events use the
  existing bounded best-effort event channel; sidecars, the SQLite index,
  API, and UI are unchanged. Per-camera overrides are not implemented. See
  [ADR 0017](docs/adr/0017-object-tracking.md).
- The tiled display needs the `inter` plugin from
  `gstreamer1.0-plugins-bad`. If it is missing, Pharus logs a warning and falls
  back to per-camera windows. `ximagesink` is the working WSLg sink;
  `xvimagesink` fails Xv initialisation, and `autovideosink` may pick
  `glimagesink` with awkward window handling. In `windows` mode the per-camera
  windows can still overlap.
- Disk limits and the save cooldown are optional. Without
  `max_files_per_camera`, `retention_days`, or `cooldown_seconds`, every
  detection frame is kept.
- Timestamp names record when the finished JPEG was written, not the camera
  exposure time. They lag capture by the pipeline latency and can lag more if
  the supervisor has a bus backlog. Counter names use the file modification
  time for retention. Metadata sidecars use the same file-completion UTC time
  in both naming modes; they are not sensor timestamps.
- Metadata sidecars and label filters require one of the supported decoder
  modes (`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, or `yolov10`).
  Enabling either with another mode fails at startup, and unknown
  `output.label_filter` labels fail at startup. The JSON schema, Rust tensor
  handling, and label filtering design are documented in
  [ADR 0006](docs/adr/0006-structured-detection-metadata.md) and
  [ADR 0007](docs/adr/0007-label-filters.md). Label filtering is frame-level;
  it does not hide boxes of other labels in a saved frame, and rejected frames
  briefly pass through the native staging writer before removal.
- `output.raw_frames = true` doubles JPEG encoding/writing and disk use while
  enabled. Raw mode always stages annotated and raw pending files and pairs
  their completion messages by PTS; caps and retention count annotated/raw
  pairs as one logical frame, so bytes per logical frame can be about twice the
  cap before sidecars. See
  [ADR 0008](docs/adr/0008-raw-frames.md).
- Statistics logs are periodic counters; the optional Prometheus endpoint is
  off by default and reports the same cumulative B2 counters. Latency is the
  native `tensor_filter` inference average, not end-to-end capture-to-disk
  latency; queue depth is sampled and `queue_max` is the peak seen. The stats
  detection branch is skipped and `detections=n/a` is logged for decoder modes
  without a Rust decoder; the metrics endpoint omits the detections series until
  available. Event channel backpressure drops events and increments drop
  counters, and a daemon restart resets in-memory counters. See
  [ADR 0009](docs/adr/0009-camera-statistics.md) and
  [ADR 0010](docs/adr/0010-events-and-metrics.md).
- The SQLite index is opt-in and requires a supported Rust detector decoder
  mode. It records frames saved while enabled (no sidecar backfill), is
  best-effort under index queue backpressure (drops are counted), and removes
  rows when caps/retention prune files. With indexing enabled, pruning uses the
  supervisor scan instead of native `multifilesink max-files`. See
  [ADR 0011](docs/adr/0011-sqlite-index.md).
- The HTTP query API is read-only, opt-in, and requires the SQLite index; it
  serves index rows plus optional indexed annotated/raw JPEGs when
  `api.serve_images = true` (default false). It never serves sidecars,
  arbitrary files, or mutations, and does not backfill sidecars. Image serving
  validates camera IDs and managed filenames as single safe path components and
  canonicalizes files under `output.root` (rejecting traversal, symlinks,
  sidecars, and non-regular files); pruned/stale rows return JSON 404s. Image/
  raw routes support single byte-range requests (`206`/`416`/`400
  invalid_range`) and send `Accept-Ranges` plus nosniff. The API has no
  built-in TLS, authentication, CORS, keep-alive, compression, or generated
  thumbnails and binds loopback by default. `/frames` supports bounded offset
  pages (`offset <= 1000000`), opaque versioned cursor keyset pages
  (`next_cursor`, filters and sort must be reused), newest/oldest sorting, and
  opt-in honest filtered totals (`include_total=true`); `/frames/{id}/neighbors`
  reconstructs detail context. API metrics are in-memory fixed-label
  `pharus_api_*` series on `/metrics` (including additive `206`/`416` status
  labels) and reset on daemon restart. Each request opens a read-only SQLite
  connection in a bounded worker; `/health` counts rows with `COUNT(*)`. See
  [ADR 0012](docs/adr/0012-http-query-api.md),
  [ADR 0013](docs/adr/0013-api-images-metrics-cursors.md), and
  [ADR 0015](docs/adr/0015-api-ui-follow-ups-and-proxy-boundary.md).
- The web UI is opt-in, read-only, and static: `api.serve_ui = true` (default
  false, requires `api.enabled = true` and the index) serves embedded assets
  only under `/ui` on the existing API listener; `/cameras`, `/labels`, and
  `/config` are additive read-only JSON helpers. The Configuration view shows
  the effective startup settings from `/config` and exposes paths and camera
  URIs, so keep the API protected by the loopback or trusted-proxy boundary.
  It is not live video: the latest view polls
  `/frames?limit=1` for the newest saved detection frame, and images/raw still
  require `api.serve_images = true` with the path-safe image routes. Disabled
  UI routes return 404 without filesystem/index access; enabled routes serve an
  explicit embedded allowlist with GET-only/no-query checks, same-origin CSP,
  and `X-Content-Type-Options: nosniff`, with no external CDN/fonts/assets and
  no sidecar or arbitrary-file exposure. There are no numbered total pages,
  generated thumbnails, built-in TLS/auth, streaming/WebRTC, or server-side UI
  state; direct detail deep links reconstruct filtered result-set context via
  `/frames/{id}/neighbors` and the UI depends on `web/dist` (committed, Node
  only needed to rebuild). Keep the loopback default or follow the trusted
  authenticated reverse-proxy guide. See [ADR 0014](docs/adr/0014-web-ui.md)
  and [ADR 0015](docs/adr/0015-api-ui-follow-ups-and-proxy-boundary.md).
- Each camera is decoded at its native frame rate even when detecting at 2 fps.
  Use the camera's sub-stream. Hardware decoding is on the roadmap.
- The saved frame is stretched to the configured `width` and `height`. Set
  those to the camera's aspect ratio.
- The CPU backend cannot keep four cameras at 5 fps on the benchmark machine.
  Use the Coral for multi-camera load; see Spike 0001 for the numbers.

## Warning: disk use

The optional safeguards are off by default. While an object stays in view,
every detect frame is saved. At 5 frames per second and roughly 100 KB per
JPEG, that is about 40 GB per day per camera in the worst case.

Set `output.max_files_per_camera`, `output.retention_days`, and
`output.cooldown_seconds` to bound this, and keep `detect_fps` low (1 or 2 is
plenty for snapshots). Metadata sidecars add a small JSON file per saved frame
when `output.metadata = true`. `output.raw_frames = true` writes a second JPEG
and optional sidecar for every kept frame, doubling disk use; caps count
annotated/raw pairs as one frame. Label filters can cut the number of saved
frames, but rejected frames still pass through the native staging writer before
removal. When the optional SQLite index is enabled, its database file also
grows with saved frames; prune events remove index rows for files deleted by
caps or retention, but rows for frames saved without limits remain.
Without limits, watch the disk and delete old folders by hand.

## Immediate next steps

1. Submit the EdgeTPU shared-model patch upstream, then re-run the setup guide
   against the packaged NNStreamer.
2. Extend `src/metadata.rs` when adding a new detector decoder mode, and add a
   synthetic tensor test for it (roadmap C1/B1; metadata and label filters share
   the decoder).
3. The SQLite index (E1), read-only HTTP query API (E3) with its opt-in image
   serving, API Prometheus metrics, cursor pagination, filtered totals,
   sorting, and image range follow-ups, and the embedded read-only web UI
   (E4: `/ui`, `/cameras`, `/labels`, deep-link result-set context) are
   implemented without changing the media pipelines. Optional motion gating
   (C2) and object tracking/lifecycle events (C3) are implemented additively.
   Future application clients
   (E2 MQTT) can consume the typed event stream and index API; remain mindful
   of the loopback/no-built-in-TLS/no-auth boundary (use
   [docs/deployment.md](docs/deployment.md) for a trusted proxy), revisit
   connection reuse or generated thumbnails/caching if query volume or public
   deployment needs grow, and design any future native GStreamer WebRTC live
   view (roadmap F6) separately rather than adding an external restreamer.
4. Re-run the contention spike after GStreamer, NNStreamer, or `libedgetpu`
   upgrades, and retest the tiled display on WSLg.
