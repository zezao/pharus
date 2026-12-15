# RFC 0001: Pharus Phase 1, Detection Frames

- Status: Accepted (revision 16)
- Date: 2026-12-11, accepted 2026-12-12, revised 2026-12-14
- Scope: Phase 1
- Related ADRs:
  - [ADR 0001](../adr/0001-one-pipeline-per-camera.md)
  - [ADR 0002](../adr/0002-native-nnstreamer-components.md)
  - [ADR 0003](../adr/0003-thin-rust-supervisor.md)
  - [ADR 0004](../adr/0004-detector-backends-and-hardware.md)
  - [ADR 0005](../adr/0005-saved-frame-output.md)
  - [ADR 0006](../adr/0006-structured-detection-metadata.md)
  - [ADR 0007](../adr/0007-label-filters.md)
  - [ADR 0008](../adr/0008-raw-frames.md)
  - [ADR 0009](../adr/0009-camera-statistics.md)
  - [ADR 0010](../adr/0010-events-and-metrics.md)
  - [ADR 0011](../adr/0011-sqlite-index.md)
  - [ADR 0012](../adr/0012-http-query-api.md)
  - [ADR 0013](../adr/0013-api-images-metrics-cursors.md)
  - [ADR 0014](../adr/0014-web-ui.md)
  - [ADR 0015](../adr/0015-api-ui-follow-ups-and-proxy-boundary.md)
- Related spike: [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md)
- Deferred work: [Roadmap](../roadmap.md)

## 1. Summary

Pharus is a small Rust daemon that runs NNStreamer pipelines. Phase 1 does one
thing:

> Watch one or more RTSP cameras or video files, detect objects on a shared
> Coral EdgeTPU (USB by default), and save every frame that contains a
> detection to disk as a JPEG with the boxes drawn on it.

Three rules shape the design:

1. **Native first.** GStreamer and NNStreamer elements do the decoding,
   detection, box drawing, gating, and saving. Rust reads the config, builds
   the pipelines, and keeps them alive. Rust never touches a video frame or
   JPEG; optional structured metadata, label filtering, and detection
   statistics decode only the detector's output tensors through an `appsink`
   branch ([ADR 0006](../adr/0006-structured-detection-metadata.md),
   [ADR 0007](../adr/0007-label-filters.md),
   [ADR 0009](../adr/0009-camera-statistics.md)). Optional observability
   outside the media path publishes typed events on a bounded non-blocking
   channel, serves a small Prometheus endpoint, can consume those events in
   an optional SQLite index, and serves an optional read-only JSON query API
   over that index plus an optional embedded read-only web UI on the same
   listener ([ADR 0010](../adr/0010-events-and-metrics.md),
   [ADR 0011](../adr/0011-sqlite-index.md),
   [ADR 0012](../adr/0012-http-query-api.md),
   [ADR 0014](../adr/0014-web-ui.md)).
2. **Finish a thin slice.** One camera end to end, then many. A demoable result
   beats an ambitious design.
3. **Runnable by a stranger.** Someone with no camera and no Coral can run
   Pharus on a video file with a CPU backend and see saved frames.

Anything not in this document is in the [roadmap](../roadmap.md).

## 2. Goals and Non-Goals

### 2.1 Goals

- Read RTSP cameras and `file://` videos, configured in TOML.
- Detect objects with NNStreamer's `tensor_filter`, using the USB Coral by
  default, PCI as an option, or a CPU backend.
- Share one Coral device/context across all cameras; share one model
  interpreter too if the backend supports it.
- Save each frame that has a detection above the threshold as a JPEG with boxes
  drawn, in a per-camera directory. Names default to counters; UTC timestamp
  names are an optional mode.
- Optionally save a JSON metadata sidecar next to each saved JPEG with the
  labels/classes, scores, boxes, and UTC capture time, in both naming modes.
- Optionally filter saved frames by label, for example `person` or `car` only,
  using the decoded detections while keeping the native drawing, score gate,
  and JPEG writer.
- Optionally save unannotated raw frames alongside the annotated frames, paired
  by the same gate, save rate, label filter, and naming rules.
- Log clear periodic and on-stop per-camera statistics for frames in, dropped,
  saved/rejected frames, detections, inference latency, queue depth, and
  pruning, without per-frame logging.
- Optionally publish typed daemon events through a bounded non-blocking channel
  with explicit drop accounting, optionally expose per-camera B2 counters,
  health metrics, and bounded API metrics in Prometheus text format, optionally
  record saved frames and their decoded detections in a SQLite index, and
  optionally serve a loopback-default read-only HTTP query API over that index
  with opt-in saved JPEG/raw image serving, cursor or bounded offset paging, and
  an optional embedded read-only web UI under `/ui` with helper endpoints for
  camera/label filters and latest saved-frame polling (no live video).
- Guarantee by construction that a detection is never attributed to the wrong
  camera.
- Isolate camera failures: a stalled or disconnected camera reconnects without
  disturbing the others.
- Keep the Rust code small.

### 2.2 Non-Goals

Everything below is deferred to the [roadmap](../roadmap.md):

- Downstream application consumers beyond the optional typed event channel,
  read-only metrics endpoint, SQLite index, read-only HTTP query API, and
  embedded read-only web UI: MQTT and Home Assistant.
- Live video, WebRTC/HLS streaming, and restreamers (future roadmap F6; a future
  live view should prefer native GStreamer WebRTC components over external
  restreamers such as go2rtc).
- Motion gating, tracking, zones, masks, review items.
- Video recording and clips.
- Multiple detectors, other accelerators, hardware decoding.
- Custom GStreamer plugins.
- Runtime add/remove of cameras and config reload.

Save cooldowns, disk caps, age retention, optional timestamped names, optional
JSON metadata sidecars, optional label filters, and optional raw frames are
available as settings. Counter names remain the default, and the cooldown, disk
safeguards, metadata, label filtering, and raw frames stay off until configured.
Periodic per-camera statistics logs are on by default every 60 seconds (and on
stop/restart); `supervision.stats_interval_seconds = 0` disables them (B2). The
optional metadata/label filter/statistics/index path is the one place Rust
decodes detector tensors (C1/B1/A4/B2/E1); the native chain still draws boxes,
gates, encodes, and writes the JPEG (and the paired raw JPEG when enabled, A6).
The optional SQLite index is off by default and consumes the typed event stream
on a dedicated bounded writer thread. The optional HTTP query API is also off
by default, requires the index, and reads it through separate read-only SQLite
connections in bounded worker threads. The optional web UI (`api.serve_ui = false` by default) is served only by that API listener from embedded static
assets, requires `api.enabled = true` (and therefore the index), and remains
read-only and non-live. API/UI follow-ups add opt-in filtered totals,
newest/oldest sorting, single byte-range image responses, deep-link detail
context reconstruction, and a documented trusted reverse-proxy TLS/auth
boundary.

## 3. Decisions at a Glance

| # | Decision | Record | Status |
|---|---|---|---|
| D1 | Output is an annotated JPEG per detection frame, counter- or timestamp-named, one directory per camera, with optional JSON sidecar | [ADR 0005](../adr/0005-saved-frame-output.md) | Accepted |
| D2 | Native NNStreamer components for detection, decoding, gating, and saving | [ADR 0002](../adr/0002-native-nnstreamer-components.md) | Accepted |
| D6 | Optional JSON metadata sidecar from detector tensors read through an appsink and decoded in Rust | [ADR 0006](../adr/0006-structured-detection-metadata.md) | Accepted |
| D7 | Optional label filter from the same decoded detections; native drawing/gating/saving stay, staging is finalized or discarded by the supervisor | [ADR 0007](../adr/0007-label-filters.md) | Accepted |
| D8 | Optional raw frames saved next to annotated frames through native mux/demux branches and paired staging | [ADR 0008](../adr/0008-raw-frames.md) | Accepted |
| D9 | Periodic and on-stop per-camera statistics from native counters plus supervisor event counts, reusing the detection appsink | [ADR 0009](../adr/0009-camera-statistics.md) | Accepted |
| D10 | Typed daemon events on a bounded non-blocking channel plus an optional loopback-default Prometheus metrics endpoint | [ADR 0010](../adr/0010-events-and-metrics.md) | Accepted |
| D11 | Optional SQLite index of saved frames and detections fed by the typed event stream through a bounded writer queue | [ADR 0011](../adr/0011-sqlite-index.md) | Accepted |
| D12 | Optional read-only, loopback-default HTTP JSON query API over the SQLite index with bounded workers, timeouts, and pages | [ADR 0012](../adr/0012-http-query-api.md) | Accepted |
| D13 | Opt-in path-safe saved-frame image serving, API metrics in Prometheus, and opaque cursor pagination for the HTTP API | [ADR 0013](../adr/0013-api-images-metrics-cursors.md) | Accepted |
| D14 | Optional embedded read-only web UI under `/ui` (Preact/TypeScript/Vite assets, no live video or external assets) with `/cameras` and `/labels` helper endpoints | [ADR 0014](../adr/0014-web-ui.md) | Accepted |
| D15 | Additive API/UI follow-ups: opt-in filtered totals, newest/oldest sorting with versioned cursors, single byte-range image responses, `/frames/{id}/neighbors` deep-link context, and reverse-proxy/TLS/auth documentation | [ADR 0015](../adr/0015-api-ui-follow-ups-and-proxy-boundary.md) | Accepted |
| D3 | Rust is a thin supervisor: config, pipeline construction, reconnect | [ADR 0003](../adr/0003-thin-rust-supervisor.md) | Accepted |
| D4 | Detector backends: USB Coral by default, PCI optional, CPU for development | [ADR 0004](../adr/0004-detector-backends-and-hardware.md) | Accepted |
| D5 | One pipeline per camera with a shared Coral device/context | [ADR 0001](../adr/0001-one-pipeline-per-camera.md) | **Accepted (Spike 0001 passed)** |
| D5c | Patch NNStreamer EdgeTPU subplugin to implement `shared-tensor-filter-key` | [Contribution note](../contributions/nnstreamer-shared-edgetpu.md) | **Implemented locally; upstream pending** |
| D5b | Fallback: one pipeline with stock `funnel` and `streamiddemux` | [ADR 0001](../adr/0001-one-pipeline-per-camera.md) | Used only if D5 and D5c fail |

## 4. Architecture

### 4.1 Who does what

| Concern | Done by |
|---|---|
| Config parsing and validation | Rust |
| Building each camera's pipeline from a template | Rust |
| Linking the decoder's video pad | Rust (one `pad-added` closure per camera) |
| Creating the output directory, choosing the counter start index, renaming completed timestamp frames | Rust |
| Reconnect, backoff, stall detection, shutdown | Rust |
| Decode, rate limit, scale, convert | GStreamer |
| Inference | NNStreamer `tensor_filter` |
| Decoding detections and drawing boxes | NNStreamer `tensor_decoder` and GStreamer `compositor` |
| Deciding whether to keep a frame | NNStreamer `tensor_if` |
| JPEG encoding and writing | GStreamer `jpegenc` and `multifilesink` |
| Optional metadata sidecar decoding and writing | Rust via `appsink` on the detector output and the supervisor thread |
| Optional label filter decision and staging finalize/discard | Rust via the same `appsink` detections; native pipeline still draws, gates, encodes, and writes staging JPEGs |
| Optional raw frame branch and pair finalization | Native source branch, `tensor_mux`/`tensor_demux`, second `jpegenc`/`multifilesink`; Rust pairs PTS completion messages and renames/discards annotated+raw together |
| Per-camera statistics | Native `videorate` in/out/drop, queue levels, `tensor_filter latency=1`, `multifilesink` stats; Rust supervisor samples properties, counts finalized/rejected/pruned frames, and reuses the appsink decoder for detection counts |
| Daemon events and metrics | Camera supervisors call non-blocking `try_send` into a bounded `sync_channel`; a consumer thread updates in-memory metrics state; an optional `TcpListener` thread serves `GET /metrics` in Prometheus text format without touching camera pipelines |
| Optional SQLite index | Event consumer forwards `FrameSaved`/`FramePruned` events with non-blocking `try_send` to a bounded queue; a dedicated `pharus-index` thread owns `rusqlite` and writes saved frames/detections/removals |
| Optional HTTP query API | A dedicated `pharus-api` listener thread and bounded per-connection workers answer read-only `GET` requests from separate read-only SQLite connections; opt-in image serving streams validated files from `output.root`, cursor queries use the indexed keyset order, and API metrics are recorded atomically for the optional Prometheus endpoint; camera supervisors and the index writer never perform HTTP work. The optional `/ui` web UI serves embedded static assets and additive `/cameras`/`/labels` helpers from the same listener |

### 4.2 Primary topology (D5): one pipeline per camera

```
 Rust process "pharus"
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ config ─► one supervisor thread per camera                              │
 │                                                                         │
 │  Pipeline "cam0"                                     Pipeline "cam1" …  │
 │  ┌───────────────────────────────────────────────┐                      │
 │  │ uridecodebin3 ─► videorate ─► videoscale ─► tee                      │
 │  │                                              │                       │
 │  │      ┌───────────────────────────────────────┴──────────┐            │
 │  │      ▼                                                  ▼            │
 │  │  preprocess ─► tensor_filter ─► tee               video queue        │
 │  │   (model size)  (shared Coral)     │                    │            │
 │  │                          ┌─────────┴─────────┐          │            │
 │  │                          ▼                   ▼          │            │
 │  │                   tensor_decoder        raw detections  │            │
 │  │                   (draws boxes)               │         │            │
 │  │                          │                    │         │            │
 │  │                          └───► compositor ◄───┼─────────┘            │
 │  │                                    │          │                      │
 │  │                          tensor_converter     │                      │
 │  │                                    └─► tensor_mux ◄┘                 │
 │  │                                           │                          │
 │  │                          tensor_if (top score ≥ threshold)           │
 │  │                                           │ yes                      │
 │  │                          tensor_decoder ─► jpegenc ─► multifilesink  │
  │  │   det. ─► appsink metadata_sink (metadata, label filter, or stats)    │
  │  │   filtered modes stage frame_pending names; supervisor keeps/discards │
 │  │   optional raw branch pairs <stem>_raw.jpg with annotated frames     │
 │  │   supervisor logs periodic native+event per-camera stats             │
 │  └───────────────────────────────────────────────┘                      │
 │                                                                         │
 │  bounded event channel ─► metrics consumer + optional bounded index     │
 │                                              queue ─► SQLite writer thread│
 │  optional API listener/worker threads ─► read-only SQLite connections   │
 │  All tensor_filter elements target the same model and share the Coral.  │
 └─────────────────────────────────────────────────────────────────────────┘
```

Properties:

- **Routing does not exist.** A detection comes back in the pipeline that sent
  the frame, so it cannot reach another camera. This removes the Python POC's
  identity bug as a class.
- **Failure isolation is real.** Reconnecting a camera stops that camera's
  pipeline and builds a new one. No pads are added to or released from a shared
  live pipeline.
- **Ownership is trivial.** Each camera thread owns its pipeline. There is no
  shared mutable "current camera".
- The pipeline string is the same for every camera, with different values
  substituted. Element names can repeat across pipelines.

### 4.3 Fallback topology (D5b): one pipeline

Used only if Spike 0001 shows that several pipelines cannot share the USB
Coral. It is the Python POC's topology with its bug fixed:

- all cameras feed one `funnel`, then one preprocess and `tensor_filter` chain,
  then one `streamiddemux`;
- each camera's branch needs a stable stream-id. Stamping it with the camera ID
  through a pad probe is an unproven detail; if event rewriting is awkward, use
  the camera's actual stream-id and map it to the tail;
- each demuxed pad goes to that camera's own tail (decoder, compositor, mux,
  gate, JPEG, file), chosen by `pad.stream_id()`, never by a "current camera"
  variable.

The config, output format, and tail are unchanged. The cost is dynamic pad
handling: reconnecting a camera means releasing a `funnel` request pad on a
live pipeline, and stock `streamiddemux` does not release individual src pads.
The fallback must keep the camera's tail alive across reconnects and reuse the
existing demux pad, or reset the shared pipeline. Tail reuse is preferred
because resetting disturbs every camera. [ADR 0001](../adr/0001-one-pipeline-per-camera.md)
has the details.

## 5. Camera Pipeline

### 5.1 Template

Rust renders this template once per camera. Values in `{braces}` come from the
config or are derived (section 5.3).

```text
uridecodebin3 name=source uri={uri}
    ! {file_pacing}videoconvert ! videoscale
    ! video/x-raw,width={width},height={height}
    ! tee name=raw

raw. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
     ! videorate name=rate drop-only=true
     ! video/x-raw,framerate={detect_fps}/1
     ! videoscale
     ! video/x-raw,width={input_width},height={input_height},format=RGB
     ! tensor_converter
     ! tensor_filter framework={framework} model={model} custom={custom}
                     shared-tensor-filter-key=pharus-detector{stats_latency}
     ! tee name=det

raw. ! queue leaky=downstream max-size-buffers=30 max-size-bytes=0 max-size-time=0
     ! comp.sink_0

det. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
     ! tensor_decoder mode=bounding_boxes
                      option1=mobilenet-ssd-postprocess
                      option2={labels}
                      option3={output_order},{threshold_percent}
                      option4={width}:{height}
                      option5={input_width}:{input_height}
     ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
     ! comp.sink_1

det. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
     ! mux.sink_0

# Optional detection branch, when output.metadata is true, output.label_filter
# is non-empty, or statistics are enabled with a supported Rust decoder mode
# (one branch when any of these are enabled).
det. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
     ! appsink name=metadata_sink sync=false async=false emit-signals=false
               max-buffers=16 leaky-type=downstream

compositor name=comp sink_0::zorder=1 sink_1::zorder=2
    ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
    ! videoconvert ! tee name=view

# Optional display branch, only when output.display is true.
# Tiled mode (default): view. ! queue ! videoconvert ! intervideosink channel={camera_id} sync=false
# Windows mode:          view. ! queue ! videoconvert ! {display_sink} sync=false
# The tiled display pipeline owns the one window and reads each camera's channel.

view. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
    ! videorate name=save_rate drop-only=true
    ! video/x-raw,framerate={detect_fps}/1
    ! tensor_converter
    ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
    ! mux.sink_1

tensor_mux name=mux
    ! tensor_if name=gate compared_value=A_VALUE
                compared-value-option=0:0:0:0,{scores_index}
                supplied-value={threshold} operator=GE
                then=TENSORPICK then-option=4 else=SKIP

gate.src_0
    ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
    ! tensor_decoder mode=direct_video ! videoconvert
    ! jpegenc quality={jpeg_quality}
    ! multifilesink location={output_root}/{camera_id}/frame%08d.jpg index={start_index}

# metadata = true adds post-messages=true to the counter sink, and enables the
# optional appsink branch above. Both naming modes then handle the sink's
# completion message and write a JSON sidecar next to the JPEG.
# naming = "timestamp" replaces the last line with a staging sink:
#     ! multifilesink location={output_root}/{camera_id}/frame_pending%08d.jpg
#                     index=1 post-messages=true
# The supervisor renames each completed file to the UTC timestamp name.
# When statistics are enabled, {stats_latency} is " latency=1", sinks get
# name=frame_sink / name=raw_frame_sink, and the appsink branch is also added
# for stats when the detector has a Rust decoder; metadata sidecars stay off
# unless output.metadata is true.
# A non-empty output.label_filter also uses the staging sink in both naming
# modes (without max-files) and the appsink branch; the supervisor renames
# frames whose decoded detections contain an allowed label and removes the
# rejected pending files.
# raw_frames = true adds a second save branch without the overlay:
#   raw. ! queue ! videorate name=save_rate_raw drop-only=true
#        ! video/x-raw,framerate={save_framerate} ! tensor_converter
#        ! queue ! mux.sink_2
# mux selects annotated+raw tensors through tensor_if (when gated) and
# tensor_demux, then each branch has jpegenc + multifilesink to staging names
# frame_pending%08d.jpg and frame_pending%08d_raw.jpg; the supervisor pairs the
# completion messages and finalizes/discards both together.
```

The template follows the Python POC's native chain, which already ran on the
target. Changes from the POC: values come from config instead of hard-coded
strings, the model's output order and the threshold are configured once, the
frame size is fixed by the pipeline, and the model-sharing key is added for
backends that support it.

Template values are inserted into a GStreamer parse string. URIs, model paths,
label paths, and output roots must be quoted or escaped by a tested helper; raw
interpolation breaks on spaces and parser-significant characters. Camera IDs
are already restricted to a safe character set. Add a template test with a space
in a path or URI.

### 5.2 How the stages work

- **`uridecodebin3`** creates its video pad asynchronously. A closure bound to
  this camera's pipeline links it to `rate`. Audio pads are ignored.
- **`videorate drop-only=true`** reduces the detection branch to `detect_fps`
  while the video and display branch stays at the source rate. A second
  `videorate` on the save branch keeps JPEG output at `detect_fps`. The
  detection `videorate` exposes `in`, `out`, and `drop` counters that the
  supervisor reads for stall detection and statistics; the save `videorate`
  exposes `drop` for save-rate/cooldown drops (sections 7.4 and 8).
- **File pacing.** For `file://` sources, `{file_pacing}` is `identity sync=true
  !`, which paces playback in real time. Without it a file would be decoded as
  fast as possible and the leaky queues would drop most frames. It is empty for
  live sources.
- **`videoscale` to `width` x `height`** fixes the size of the saved frame, so
  the box overlay (`option4`) always matches the video it is drawn on. The frame
  is stretched if the camera's aspect ratio differs, so set `width` and `height`
  to the camera's aspect ratio.
- **Detect branch.** A second `videoscale` makes the model input. The
  `tensor_filter` runs the detector. Its four output tensors are boxes,
  classes, scores, and count, in the order given by `output_order`.
- **Overlay branch.** `tensor_decoder mode=bounding_boxes` turns the detections
  into a transparent video overlay of the same size as the saved frame.
  `compositor` draws it on the video. The video and overlay are paired by
  timestamp inside `compositor`.
- **Gate.** `tensor_mux` combines the four raw detection tensors (indexes 0 to
  3) with the annotated frame as a fifth tensor (index 4). `tensor_if` looks at
  the first value of the scores tensor and passes tensor 4 only when it is at
  or above the threshold. Otherwise the frame is skipped.
- **Save.** `tensor_decoder mode=direct_video` turns the tensor back into video.
  `jpegenc` and `multifilesink` write counter or staging names. In un-filtered
  counter mode the files are `frame00000001.jpg`, `frame00000002.jpg`, and so
  on. In timestamp mode or when a label filter is active, the supervisor
  handles the `GstMultiFileSink` completion messages and either renames each
  `frame_pendingNNNNNNNN.jpg` to a final counter/timestamp name or removes it
  when the label filter rejects it. See section 7.
- **Optional raw branch (A6).** When `output.raw_frames = true`, `raw.` (before
  the overlay) also feeds a `videorate name=save_rate_raw` at the same save
  rate, `tensor_converter`, and `mux.sink_2`. The mux carries detection tensors
  (indexes 0..N-1), the annotated frame tensor (index N), and the raw frame
  tensor (index N+1). With the score gate, `tensor_if` picks indexes N and N+1
  on a passing frame; `tensor_demux` splits them onto `src_0` (annotated) and
  `src_1` (raw). Without a score gate, `tensor_mux` feeds `tensor_demux`
  directly with `tensorpick=N,N+1`. Each branch has its own native
  `jpegenc`/`multifilesink`; the raw branch has no overlay. Both write staging
  pending files and the supervisor pairs/finalizes or discards them together
  (section 7.3). See [ADR 0008](../adr/0008-raw-frames.md).
- **Optional detection branch.** When `output.metadata = true`,
  `output.label_filter` is non-empty, statistics are enabled with a supported
  Rust decoder mode, or `index.enabled = true` with a supported decoder, `det.`
  also feeds a leaky queue and `appsink name=metadata_sink` (one branch even if
  several are enabled). The
  camera supervisor drains samples from it without streaming-thread callbacks,
  copies the small detector output tensors into Rust (four float tensors for
  SSD, one for YOLO), and decodes labels/classes, scores, and boxes. Detection
  buffers are keyed by PTS in a bounded queue. The sink's completion message
  carries the saved buffer's PTS; the supervisor matches it to the decoded
  detections and either writes a JSON sidecar next to the final JPEG, keeps a
  label-matching staged frame and renames it, or removes a rejected staged
  frame. Statistics reuse the same decoded samples to count detections without
  writing sidecars unless `output.metadata` is enabled; the optional SQLite
  index reuses them to record detections without requiring sidecars.
  Unsupported decoder modes skip this branch and log `detections=n/a` (index
  enabled rejects unsupported modes at startup). Un-filtered counter mode
  enables `post-messages=true` only when metadata or indexing is enabled. See
  sections 7, 7.1, 7.4, and 7.6,
  [ADR 0006](../adr/0006-structured-detection-metadata.md),
  [ADR 0007](../adr/0007-label-filters.md),
  [ADR 0009](../adr/0009-camera-statistics.md), and
  [ADR 0011](../adr/0011-sqlite-index.md).
- **Statistics properties.** With statistics enabled, `tensor_filter` sets
  `latency=1` and exposes its recent-10-inference average in microseconds via
  the `latency` property. The supervisor samples `videorate` in/out/drop
  counters, queue `current-level-buffers`, and `multifilesink` sink `stats`
  without adding streaming callbacks. See section 7.4 and
  [ADR 0009](../adr/0009-camera-statistics.md).
- **Optional index events.** With `index.enabled = true`, counter mode adds
  `post-messages=true` and omits sink `max-files` so the supervisor sees every
  saved frame and every pruned file. `FrameSaved` events include completion
  time, dimensions, optional raw filename, and decoded detections;
  `FramePruned` events remove matching index rows. The media pipeline still
  writes JPEGs natively. See section 7.6 and
  [ADR 0011](../adr/0011-sqlite-index.md).
- **Leaky queues** between stages drop the oldest frames when something is
  slow, so a slow detector never stalls decoding. Queue sizes are the POC's
  values scaled down. Memory is bounded: 30 frames of 1280x720 video is about
  40 MB per camera.

### 5.3 Config values to template values

| Template value | Source |
|---|---|
| `uri`, `detect_fps`, `width`, `height` | camera config |
| `camera_id` | camera config `id` |
| `framework`, `custom` | detector `backend` and `device` (see [ADR 0004](../adr/0004-detector-backends-and-hardware.md)) |
| `model`, `labels`, `input_width`, `input_height`, `output_order` | detector config |
| `threshold` | detector `score_threshold` (for example `0.6`) |
| `threshold_percent` | `round(score_threshold * 100)` (for example `60`) |
| `scores_index` | third number of `output_order` (`0:1:2:3` gives `2`; `3:2:1:0` gives `1`) |
| `jpeg_quality`, `output_root`, `naming`, `metadata`, `label_filter`, `raw_frames` | output config |
| `stats_latency` | ` latency=1` when `supervision.stats_interval_seconds > 0` or metrics are enabled, else empty; sink names and the stats detection appsink branch follow the same flag and Rust decoder availability |
| `index_events` | when `index.enabled = true`, counter sinks get `post-messages=true` and omit `max-files`; the detection appsink branch is added even when stats logging is disabled |
| `start_index` | counter mode: one more than the highest existing counter file number or counter sidecar number in the camera's directory, or `1` if there is none; also the next counter index used by supervisor finalization for label-filtered staged frames |
| `file_pacing` | `identity sync=true ! ` when `uri` starts with `file://`, else empty |

The threshold is set once in the config. It appears twice in the pipeline, in
`tensor_decoder` (which boxes to draw) and in `tensor_if` (which frames to
keep), and both values come from the same config entry. `tensor_decoder` takes
a whole percentage, so the implementation should derive an integer percent
(for example with `round` and a small epsilon) instead of comparing a parsed
float to an exact multiple of `0.01`.

Phase 1 hardcodes `tensor_decoder option1=mobilenet-ssd-postprocess`. That is
appropriate for the POC's model but couples the template to this model family.
Other decoder modes need a new config field and are out of scope for Phase 1.

## 6. Shared Coral Device

All cameras use the same model, framework, and options. Each camera's
`tensor_filter` includes the same `shared-tensor-filter-key` to request model
sharing.

Model sharing is not guaranteed. The property exists for every subplugin, but
the subplugin must implement the shared-model helpers. In the current
NNStreamer tree the TensorFlow Lite subplugin does, while the EdgeTPU subplugin
builds its own interpreter. The primary topology needs the pipelines to share
the EdgeTPU device/context; it does not require a shared interpreter. If the
key is ignored, each pipeline may load its own model.

- Pharus must be the only process using the Coral.
- The patched EdgeTPU subplugin shares one model, context, and interpreter per
  key, and serializes invocations through the interpreter's lock. At a few
  cameras and 1 to 5 fps each, the measured contention is acceptable.
- [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md) observed the
  shared-interpreter variant with two pipelines and recorded unchanged
  throughput versus separate keys with about 17 MB less RSS.
- The fallback topology (section 4.3) remains available if device sharing fails
  on another target.

## 7. Output

Counter names (default, `output.naming = "counter"`):

```
<root>/<camera-id>/frame00000001.jpg
<root>/<camera-id>/frame00000002.jpg
...
```

Timestamp names (`output.naming = "timestamp"`):

```
<root>/<camera-id>/frame_20261213T161845.123456789Z.jpg
<root>/<camera-id>/frame_20261213T161845.123456789Z_1.jpg
...
```

With `output.raw_frames = true`, each kept frame also has an unannotated
`<stem>_raw.jpg` sibling (for example `frame00000001_raw.jpg` or
`frame_20261213T161845.123456789Z_raw.jpg`), named with the same counter or UTC
timestamp stem and collision suffix. With `metadata = true`, both JPEGs get
their matching `<stem>.json` / `<stem>_raw.json` sidecars. See section 7.3.

- Annotated JPEGs have the boxes drawn on them, at `width` x `height`; optional
  raw siblings are unannotated at the same size. Both naming modes use the same
  per-camera directory.
- Counter names keep the existing behavior. The capture time is the file's
  modification time, accurate to the pipeline latency. Rust creates
  `<root>/<camera-id>/` before starting a pipeline, and sets `start_index` so
  that a restart never overwrites existing counter files.
- Timestamp names are `frame_YYYYMMDDTHHMMSS.NNNNNNNNNZ.jpg` in UTC. Nine
  fractional digits give nanosecond precision, more than enough for any
  configured `detect_fps`, and the names sort in time order.
- The timestamp is the UTC wall-clock time when the supervisor handles the
  `multifilesink` completion message for the finished JPEG. It is not the
  camera exposure time: it lags capture by the decode, detect, overlay, JPEG,
  and write pipeline latency, and can be later if the supervisor has a bus
  backlog. It is intended for human browsing and one-camera ordering, not for
  millisecond cross-camera comparisons.
- Timestamp mode writes `frame_pendingNNNNNNNN.jpg` through `multifilesink
  post-messages=true`, then renames the completed file. The rename never
  overwrites an existing name; an optional `_1`, `_2`, ... suffix resolves a
  collision. Stale pending files are removed at startup, and the bus is drained
  on stop so the last frame is flushed.
- Counter and timestamp files do not overwrite each other when the mode
  changes. The counter start-index scan ignores timestamp names, and timestamp
  names have a different layout. It does include an orphaned
  `frameNNNNNNNN.json` counter sidecar so a restart cannot overwrite it.
- Optional `max_files_per_camera` and `retention_days` settings bound disk use
  across restarts, including both naming styles and files from earlier runs,
  and `cooldown_seconds` keeps a minimum gap between saved frames. All default
  to unlimited or zero. Pruning removes the matching `.json` sidecar when it
  deletes a frame; sidecars do not count against the frame cap and unrelated
  JSON files are never touched. See the disk warning in the
  [README](../../README.md#warning-disk-use) and the [roadmap](../roadmap.md).

### 7.1 Optional metadata sidecar

With `output.metadata = true`, each saved JPEG `<stem>.jpg` gets a JSON sidecar
`<stem>.json` in the same camera directory, in both counter and timestamp
naming modes. When `output.raw_frames = true`, each raw `<stem>_raw.jpg` also
gets `<stem>_raw.json` with the same schema, completion time, and detections.
Collision suffixes belong to the stem, so timestamp collisions produce matching
pairs such as `frame_...Z_1.jpg` and `frame_...Z_1.json`.
Sidecars are written with exclusive creation and are never overwritten.

```json
{
  "camera_id": "cam0",
  "filename": "frame00000001.jpg",
  "timestamp": "2026-12-13T16:18:45.123456789Z",
  "timestamp_unix_ns": 1797265125123456789,
  "width": 640,
  "height": 360,
  "detections": [
    {
      "label": "person",
      "class_id": 0,
      "score": 0.923456,
      "box": { "x": 12, "y": 8, "width": 96, "height": 180 },
      "normalized_box": {
        "xmin": 0.01875,
        "ymin": 0.022222,
        "xmax": 0.16875,
        "ymax": 0.522222
      }
    }
  ]
}
```

- `timestamp` is UTC with nanosecond precision. In timestamp naming mode it is
  the exact instant in the JPEG filename; both modes record the time the
  supervisor handled the `multifilesink` completion message. It lags camera
  exposure by pipeline latency and is not a sensor timestamp.
- `detections` contains the detections above the configured/drawn threshold,
  using the configured label file. Boxes are in saved-frame pixels and match
  the native decoder/draw scaling; `normalized_box` has clamped 0 to 1
  coordinates. An empty array is only possible when detection decoding is not
  active (for example an unsupported decoder or stats/metadata/index/tracking/
  label-filter all disabled); when Rust detection decoding is active, frames
  with no decoded detections are discarded before a final name or sidecar is
  written, including for non-gated YOLO pipelines.
- Rust tensor handling (C1/B1): the supervisor reads `GstSample`s from
  `metadata_sink`. Static `other/tensor`/`other/tensors` buffers hold one memory
  per tensor with raw native-endian elements; flexible buffers carry a 128-byte
  `GstTensorMetaInfo` header (magic `0xfeedcced`, NNStreamer type code, and
  dimensions) before each payload. Rust maps and copies only the scalar
  detector outputs into a `Vec<f32>`, never video frames or JPEG bytes.
  Supported decoder modes are `mobilenet-ssd-postprocess`, `yolov5`,
  `yolov8`, and `yolov10`; enabling metadata with another mode fails at
  startup.
- Pairing uses the detection buffer PTS against the completion message's
  `timestamp` (saved buffer PTS). The supervisor drains appsink samples before
  handling a message, keeps a bounded 256-frame PTS queue with exact/nearest
  matching and drops older skipped frames, and clears the queue when a looping
  file seeks to the start.
- Start-index scanning counts an existing counter sidecar, timestamp rename
  treats an existing companion `.json` as a collision, and pruning deletes a
  frame's matching sidecar. Unrelated and orphan JSON files are never touched.
- The option defaults to `false`, so existing output is unchanged unless it is
  enabled. Schema details and alternatives are in
  [ADR 0006](../adr/0006-structured-detection-metadata.md).

### 7.2 Optional label filter

With `output.label_filter = ["person", "car"]`, Pharus saves a frame only when
at least one decoded detection above the configured threshold has an allowed
label. The list defaults to empty, so existing output is unchanged unless it is
configured. Every listed label must exist in the detector's label file and the
detector decoder mode must be one of the Rust-supported modes
(`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, or `yolov10`); unknown labels
or unsupported modes fail at startup.

- The native `tensor_if` score gate, box overlay, `compositor`, `jpegenc`, and
  `multifilesink` stay in place. Label filtering is frame-level: all detections
  at or above the threshold remain drawn on the saved frame and listed in the
  metadata sidecar.
- When label filtering is active, both naming modes write
  `frame_pending%08d.jpg` with `index=1 post-messages=true` (no `max-files` on
  the staging sink; the supervisor handles caps). The supervisor decodes the
  same `appsink` detections as metadata and matches them to the completion
  message PTS.
- A matching frame is renamed collision-safely to the next `frameNNNNNNNN.jpg`
  in counter mode or to the UTC timestamp name in timestamp mode, and gets its
  JSON sidecar when `output.metadata = true`. A non-matching frame is removed
  from its pending name: it never reaches a final name, does not consume a
  counter number, and writes no sidecar.
- Stale pending files are removed at startup when timestamp naming or label
  filtering is active. Pruning ignores pending files; caps and retention count
  and order only final frames and remove their matching sidecars. Rejected
  frames may briefly pass through the native staging writer before the
  supervisor removes them. Design details are in
  [ADR 0007](../adr/0007-label-filters.md).

### 7.3 Optional raw frames

With `output.raw_frames = true`, each saved frame also has an unannotated
`<stem>_raw.jpg` sibling in the same camera directory. The option defaults to
`false`, so existing output is unchanged unless enabled.

- The raw branch comes from `raw.` before `compositor` and is paired with the
  annotated branch through `tensor_mux`/`tensor_demux` and the same detector
  score gate, save rate/cooldown, and label filter. With `gate = false`,
  `tensor_mux`/`tensor_demux` still keep the two video branches synchronized.
- Raw mode always writes staging pending files (`frame_pending%08d.jpg` and
  `frame_pending%08d_raw.jpg` with `index=1 post-messages=true`) in both naming
  modes. The supervisor pairs their completion messages by saved PTS (bounded
  256-frame pending map). A label-rejected pair removes both pending files and
  consumes no counter number. A kept pair is renamed together with matching
  counter or timestamp name and collision suffix (`rename_to_counter_pair` /
  `rename_to_timestamped_pair`), avoiding existing annotated/raw frames and both
  matching sidecars. With `metadata = true`, both final JPEGs get sidecars with
  the same UTC timestamp and detections.
- Counter scanning includes raw counter frames and raw sidecars; pending
  cleanup removes both annotated and raw staging names at startup when raw
  frames, timestamp naming, or label filtering is active. Pruning treats an
  annotated/raw pair as one logical frame for caps and retention and deletes
  both JPEGs and both sidecars together; orphan raw frames are managed by their
  raw name/time. Unrelated and pending files are never touched.
- Every kept frame is encoded and written twice while raw frames are enabled,
  and raw mode uses supervisor finalization even in plain counter mode. See
  [ADR 0008](../adr/0008-raw-frames.md).

Rationale and alternatives: [ADR 0005](../adr/0005-saved-frame-output.md).

### 7.4 Per-camera statistics

`supervision.stats_interval_seconds` defaults to 60 seconds and may be set to
`0` to disable statistics. While streaming, each camera supervisor logs one
stats line at that interval and one final line when the pipeline stops or
restarts; there is no per-frame logging. A line looks like:

```text
pharus[cam0]: stats: frames_in=120 frames_out=10 dropped=110 detect_dropped=108 save_dropped=2 saved=8 rejected=0 detections=15 latency_ms=18.400 queue_max=3 pruned=0
```

- `frames_in`, `frames_out`, and `detect_dropped` come from the detection
  `videorate` (`in`, `out`, `drop`). `save_dropped` comes from the save
  `videorate`'s `drop`. `dropped` is `detect_dropped + save_dropped + rejected`.
- `saved` counts finalized logical frames (annotated/raw pair once) via
  `multifilesink` sink `stats.rendered` in plain counter mode, or via
  supervisor acceptance in metadata/timestamp/filter/raw modes. `rejected`
  counts label-filter rejections, discarded pending pairs, and failed
  finalizations. `pruned` counts frames removed by caps or retention without
  reducing `saved`.
- `detections` is the number of decoded detections from the reused
  `metadata_sink` appsink branch; it is `n/a` when the detector decoder mode has
  no Rust decoder and that branch is skipped. Sidecars remain off unless
  `output.metadata = true`.
- `latency_ms` is the native `tensor_filter` average over its recent 10
  inferences in milliseconds, or `n/a` before a measurement. It is inference
  latency, not end-to-end capture-to-disk latency. `queue_max` is the highest
  sampled `current-level-buffers` across the pipeline's queues.
- Native counters reset when a pipeline restarts. The supervisor accumulates
  deltas into cumulative per-camera totals across pipeline restarts and resets
  only per-run baselines and current latency on a new pipeline. Score-gated
  frames are not separately counted as dropped because `tensor_if` has no
  counter. Statistics do not change file names, sidecars, filters, raw pairing,
  cooldowns, caps, retention, or restart safety.
- The design and alternatives are in
  [ADR 0009](../adr/0009-camera-statistics.md).

### 7.5 Optional events and metrics endpoint

Camera supervisors publish typed `DaemonEvent` values (camera lifecycle
transitions, errors, saved/rejected frames, detection updates, stats updates,
and periodic/final stats summaries) through a bounded
`std::sync::mpsc::sync_channel` (`src/events.rs`). `EventPublisher::try_send`
never blocks: a full queue or disconnected consumer returns `Full` or
`Disconnected` and increments explicit published/dropped counters. An
`EventConsumer` thread preserves order, applies events to in-memory metrics
state, and drains queued events on shutdown. The event channel is internal and
always present; there is no async runtime and no new streaming callback.

`[metrics]` defaults to disabled and binds nothing:

```toml
[metrics]
enabled = false              # Prometheus-style GET /metrics; default false
bind = "127.0.0.1:9100"      # loopback IP:PORT by default
event_queue_capacity = 256   # bounded event queue; must be positive
```

When enabled, the daemon binds the listener before camera supervisors start and
fails clearly if the address cannot bind. `GET /metrics` returns Prometheus text
format with per-camera B2 counters (`pharus_camera_frames_in_total`,
`frames_out`, `detect_dropped`, `save_dropped`, `dropped`, `saved`, `rejected`,
optional `detections`, optional `inference_latency_milliseconds`, `queue_max`,
`pruned`), camera health (`pharus_camera_up`, `pharus_camera_restarts_total`,
`pharus_camera_errors_total`), event channel capacity/published/dropped
counters, metrics request count, and process start/uptime/RSS/build info.
Unknown routes return 404, non-GET methods return 405, malformed requests return
400, and oversized headers return 431. Each connection runs in a bounded worker
with short socket timeouts and a deadline, so slow or malformed clients cannot
block cameras or other scrapes. Shutdown stops and joins the listener and
workers promptly.

B2 `StatsTracker` remains the source of truth. With metrics enabled, the
supervisor samples stats about once per second for the endpoint even between
long log intervals. Periodic/final log format and `stats_interval_seconds`
cadence are unchanged. Enabling metrics while `stats_interval_seconds = 0`
keeps log lines disabled but enables the B2 stats collection hooks needed for
counters. With metrics disabled (the default), pipeline rendering, saved files,
logs, and B2 behavior are unchanged.

Counters are cumulative since each camera supervisor started and survive
pipeline restarts; a daemon process restart resets per-camera, event, request,
and process counters. `pharus_camera_dropped_total` uses the B2 definition
(`detect_dropped + save_dropped + rejected`), saved annotated/raw pairs count
once, and pruning increments `pruned` without reducing `saved`. Optional
detection/latency series are omitted until available. Event drops are best-effort
backpressure accounting; periodic cumulative snapshots re-establish exact B2
totals. Metrics never change saved names, sidecars, label filters, raw pairing,
cooldowns, caps, retention, or restart safety. Details and alternatives are in
[ADR 0010](../adr/0010-events-and-metrics.md).

### 7.6 Optional SQLite index

`[index]` defaults to disabled and writes nothing:

```toml
[index]
enabled = false                    # optional SQLite index; default false
path = "pharus-index.sqlite3"      # created only when enabled
```

- With the default `enabled = false`, no database file is created and output,
  logs, events, metrics, and pruning are unchanged. When enabled, the detector
  decoder mode must be one of the Rust-supported modes; otherwise startup fails
  clearly. `index.path` must be non-empty and not a directory; missing parent
  directories are created. Open/schema failures fail startup with the path.
- The event consumer forwards `FrameSaved` and `FramePruned` events to a
  bounded index queue (capacity 256) with non-blocking `try_send`. Full or
  disconnected submissions increment counters instead of blocking. A dedicated
  `pharus-index` thread owns the `rusqlite::Connection`, applies events in order,
  logs runtime errors, and drains/checkpoints on shutdown. Camera supervisors
  never touch SQLite.
- `FrameSaved` carries `camera_id`, final `filename`, optional `raw_filename`,
  `timestamp_unix_ns`, `width`, `height`, and decoded `detections`;
  `FramePruned` carries `camera_id` and removed `filename`. Prune events are
  emitted at startup, periodic pruning, and stop only when indexing is enabled.
  With indexing enabled, native `multifilesink max-files` is omitted so the
  supervisor scan handles caps and emits prune events for every removed frame.
- Indexing works without `output.metadata = true` and never writes sidecars;
  metadata sidecars remain opt-in. Label-filter rejected frames, discarded
  pending pairs, and failed renames are not indexed. An annotated/raw pair is
  one row with `raw_filename`; pruning removes the row and its detections.
- The SQLite schema (`user_version = 1`, WAL, foreign keys) has `frames` rows
  keyed by unique `(camera_id, filename)` with timestamp in UTC string and
  nanoseconds, dimensions, and optional raw filename, and `detections` rows
  with `frame_id`, `label`, `class_id`, `score`, pixel box, and normalized box.
  Inserts are transactional and idempotent on duplicate frame names; deleting a
  frame cascades its detections. Rows persist across daemon restarts; only
  frames saved while indexing is enabled are added (no sidecar backfill).
- Enabling the index while `supervision.stats_interval_seconds = 0` keeps stats
  log lines off, while enabling the detection collector and completion messages
  the index needs. B2 log format, intervals, metrics semantics, naming,
  sidecars, filters, raw pairing, cooldowns, caps, retention, and restart
  safety remain unchanged. Details and alternatives are in
  [ADR 0011](../adr/0011-sqlite-index.md).

### 7.7 Optional HTTP query API

`[api]` defaults to disabled and binds nothing:

```toml
[api]
enabled = false                 # read-only HTTP query API; requires index.enabled
bind = "127.0.0.1:8080"         # loopback IP:PORT by default
max_connections = 16            # bounded concurrent workers (1..=256)
request_timeout_ms = 2000       # request/response deadline (1..=60000 ms)
default_limit = 50              # default GET /frames page size
max_limit = 200                 # maximum GET /frames page size (1..=1000)
serve_images = false            # true serves indexed JPEGs at /frames/{id}/image and /raw
```

- The API is a read-only application-layer consumer of the E1 index. With
  `enabled = false`, no socket is bound, no thread is started, and no API state
  is created. Enabling the API without `index.enabled = true` fails config
  validation clearly; invalid binds/limits/timeouts fail validation too.
- `src/api.rs` uses a dependency-free `std::net::TcpListener` and bounded
  per-connection worker threads (no new HTTP crate or async runtime). Each
  worker has short socket I/O timeouts, a `request_timeout_ms` deadline, a
  hard 8 KiB request-header limit, and checks an atomic shutdown flag. Excess
  connections over `max_connections` are dropped and counted. Slow, malformed,
  or stalled clients cannot block other requests, camera supervisors, events,
  or index writes.
- `ApiServer::start`/`start_with_metrics` validates read-only SQLite access and
  the schema version, validates and canonicalizes `output.root` when
  `serve_images = true`, then binds the listener. It runs in `main` after
  `IndexService::start` (which creates/opens the schema) and before camera
  supervisors start, so explicit setup failures fail fast. On shutdown the API
  server stops before the event consumer and index writer.
- All API queries use separate read-only SQLite connections
  (`SQLITE_OPEN_READ_ONLY`, `PRAGMA query_only = ON`, five-second busy timeout),
  never write/checkpoint/configure journal mode, and tolerate concurrent WAL
  readers. They are parameterized, deterministic, and bounded.
- `GET /health` returns JSON status/version and frame/detection counts.
  `GET /frames` returns frame summaries ordered newest first
  (`timestamp_unix_ns DESC, camera_id ASC, filename ASC`) by default with
  optional `camera`, `label`, inclusive `from_unix_ns`/`to_unix_ns`, `limit`,
  `sort=newest|oldest`, `include_total=true|false` (adds filtered `total` when
  true, omitted otherwise), and either bounded `offset` pagination
  (`offset <= 1_000_000`) or an opaque `cursor` parameter (mutually exclusive
  with `offset`; malformed/oversized/mismatched-sort cursors return `400
  invalid_query`). Cursor traversal is keyset-based on
  `(timestamp_unix_ns, camera_id, filename)` (`v1.` newest, `v2.` oldest) and
  continues correctly across ties and when the cursor row was pruned; clients
  must reuse the same filters and sort for every page. Responses keep `frames`,
  `limit`, `offset`, `count`, and `has_more`, and add nullable `next_cursor`
  (present when `has_more` is true). `GET /frames/{id}` returns one frame with
  its detections. `GET /frames/{id}/neighbors` accepts the same filters/sort
  and returns filtered `position`/`total` plus adjacent `previous`/`next`
  summaries for detail deep-link context. Only `GET` is accepted; unknown
  routes return 404, non-GET methods return 405 with `Allow: GET`,
  bad/malformed/oversized requests return 400/408/431, and errors use a JSON
  error object. There are no mutation or sidecar-serving endpoints.
- With `serve_images = true`, `GET /frames/{id}/image` serves the indexed
  annotated JPEG and `GET /frames/{id}/raw` serves the indexed `raw_filename`
  sibling (404 when absent). With the default `false`, both routes return 404
  before SQLite or filesystem access and startup does not inspect the output
  root. Enabled image routes accept only `GET` with no query parameters,
  resolve the path from the SQLite row, validate camera IDs and managed
  annotated/raw filenames as single safe path components, reject `..`, path
  separators, NULs, control characters, sidecars, arbitrary files, symlink
  escapes, and non-regular files, and canonicalize the camera directory and
  file under the configured `output.root`. Missing/pruned/stale rows or files
  return clear JSON 404s. Success sends `Content-Type: image/jpeg`,
  `Content-Length`, `Accept-Ranges: bytes`, `X-Content-Type-Options: nosniff`,
  and `Connection: close`, streaming in bounded chunks with the same
  request-deadline and shutdown checks. A single `Range: bytes=...` header
  returns `206 Partial Content`/`Content-Range`; unsatisfiable ranges return
  `416` with `Content-Range: bytes */total`, and malformed/multi/duplicate
  ranges return `400 invalid_range`. An unusable output root when
  `serve_images = true` fails startup clearly.
- API request/lifecycle metrics are recorded atomically whether or not
  `metrics.enabled` is true, and exposed only by the existing `GET /metrics`
  endpoint as additive `pharus_api_*` series: fixed route/status
  `pharus_api_requests_total`, active connections gauge, fixed-reason
  connection-limit/spawn rejection counters, query/internal error counters, and
  query duration sum/count summary. Additive fixed `206`/`416` status labels
  cover image ranges, and `invalid_range` counts as a query error. Labels never
  contain raw paths, query values, or Range headers; existing B4 metric names
  and output stay compatible.
- The API is loopback-default and has no built-in TLS/auth/keep-alive/
  compression; trusted reverse-proxy/TLS/auth deployment is documented in
  [docs/deployment.md](../deployment.md). Media pipelines, camera supervision, naming,
  sidecars, filters, raw pairing, caps, retention, B2 stats, B3 events, B4
  metrics, and E1 index semantics are unchanged. Details and tradeoffs are in
  [ADR 0012](../adr/0012-http-query-api.md) and
  [ADR 0013](../adr/0013-api-images-metrics-cursors.md).

### 7.8 Optional embedded web UI

`[api]` adds `serve_ui`, a boolean defaulting to `false`:

```toml
[api]
enabled = true                  # required for the UI
serve_images = false            # true serves indexed JPEGs at /frames/{id}/image and /raw
serve_ui = false                # true serves the embedded read-only web UI under /ui
```

- The web UI is a small Preact + TypeScript + Vite application under `web/`.
  Its production build (`web/dist`, fixed filenames `index.html`,
  `assets/app.js`, `assets/app.css`, and `favicon.svg`, base `/ui/`) is
  committed and embedded in the Rust binary through an explicit allowlist in
  `src/ui.rs` (`include_bytes!`). Normal `cargo build` needs no Node; UI
  changes rebuild with `npm --prefix web ci && npm --prefix web run build`.
  The same-origin UI loads no external CDN, fonts, images, or assets, renders
  all values as escaped text (no unsafe `innerHTML`), and uses hash routes
  such as `/ui/#/frames`, `/ui/#/frames/{id}`, and `/ui/#/latest`.
- `api.serve_ui = true` requires `api.enabled = true` and therefore
  `index.enabled = true`; invalid combinations fail config validation. The UI
  has no separate listener. With the default `false`, `/ui` and all `/ui/...`
  paths return the normal JSON `404 not_found` without SQLite, filesystem, or
  asset access.
- When enabled, only the explicit embedded allowlist is served (`/ui`, `/ui/`,
  `/ui/index.html`, `/ui/assets/app.js`, `/ui/assets/app.css`,
  `/ui/favicon.svg`) with exact content types. UI routes accept only `GET`, no
  query parameters, and the existing bounded API workers, deadlines, header
  limit, and shutdown checks. Unknown assets, traversal attempts, and arbitrary
  files return JSON `404`. UI responses set the same-origin CSP
  `default-src 'self'; img-src 'self'; script-src 'self'; style-src 'self'`,
  `X-Content-Type-Options: nosniff`, and `Cache-Control: no-cache`.
- Two minimal read-only helpers over the index support the UI:
  `GET /cameras` returns `{"cameras":[{camera_id, frame_count,
  latest_timestamp, latest_timestamp_unix_ns}, ...]}` ordered by camera ID;
  `GET /labels` returns `{"labels":[...]}` with distinct indexed labels ordered
  by label. Both are GET-only, reject query parameters, use the existing
  read-only SQLite worker path, and return empty arrays on an empty index.
  Existing `/health`, `/frames`, `/frames/{id}`, `/image`, `/raw`, and fixed
  `pharus_api_*` metric route/status series behavior is unchanged; helper/UI
  requests use the existing `unknown` route label.
- The app shell shows Pharus health/status from `/health` (version and
  frame/detection totals) and supports light/dark themes with CSS custom
  properties. The frames browser filters by camera, label, UTC time presets or
  custom UTC from/to, newest/oldest sort, and page size, and shows honest
  filtered totals; it lists frame cards with annotated images when enabled,
  camera, UTC timestamp, filename, detection count, and raw indicator; cursor
  pagination uses `next_cursor` with Load more (no numbered total pages);
  filter, sort, and cursor state are preserved in the hash URL. Loading, empty,
  error/retry, and image-disabled states are shown.
- Frame detail shows the annotated image (or raw sibling when present and
  image serving works), metadata, a detections table (label, class ID, score,
  pixel box, normalized box), an optional client-side SVG box overlay from
  `normalized_box`, and Previous/Next navigation in the loaded result set,
  reconstructing filtered context through `/frames/{id}/neighbors` for direct
  deep links and preserving filter/sort query state on detail hashes.
  The latest saved-frame view is explicitly labeled as the newest saved
  detection frame, not live video; it polls `/frames?limit=1` (with optional
  camera/label filters) at off/2/5/10 second intervals, supports manual
  refresh, pauses while the tab is hidden, never overlaps requests, and keeps
  the last good frame with status/error on transient failures.
- Images and raw siblings still require `api.serve_images = true` and the
  path-safe routes from ADR 0013; the UI never requests sidecars or arbitrary
  files. Missing/stale/pruned images and disabled image serving show an
  explicit unavailable placeholder. The UI remains loopback-default and has no
  built-in TLS or auth; enabling it adds neither live video nor WebRTC/
  streaming. Native GStreamer WebRTC live viewing is deferred to roadmap F6
  and needs its own design; external restreamers such as go2rtc are not
  required.
- The stack, embedding, security limits, and future live direction are recorded
  in [ADR 0014](../adr/0014-web-ui.md); the API/UI follow-ups and reverse-proxy
  boundary are in
  [ADR 0015](../adr/0015-api-ui-follow-ups-and-proxy-boundary.md).

## 8. Camera Lifecycle and Supervision

Each camera has one supervisor thread (standard library threads, no async
runtime). It runs this loop:

```
loop:
    start_index = next free counter number in <root>/<camera-id>/   (counter mode)
    render the template, build the pipeline, set it to PLAYING
    drain detection appsink samples and handle saved-frame messages while waiting
        (rename/discard staged frames or annotated+raw pairs for timestamp/raw/label filter; write sidecars;
         count stats)
    periodic stats log every stats_interval_seconds
    wait until one of:
        - the bus reports an ERROR                  → restart
        - EOS, and loop = false                     → stop this camera
        - EOS, and loop = true                      → flushing seek to 0, continue
        - videorate "in" counter unchanged for
          stall_timeout_seconds                     → restart
        - shutdown requested                        → stop
    handle timestamp/metadata save messages while waiting
    sample final native stats before stopping
    set the pipeline to NULL
    drain remaining save messages, finalize last staged frames/pairs, write last sidecars, prune, log final stats, then stop
    wait for the backoff delay (1 s, doubling, up to 30 s;
        reset to 1 s after 60 s of continuous streaming)
```

- Every state change (starting, streaming, restarting with the reason, stopped)
  is logged with the camera ID and published as a typed lifecycle event with
  non-blocking `try_send`. Periodic and final per-camera statistics lines use
  the same prefix and also publish stats update/summary events. Saved frames
  publish `FrameSaved` with completion time, dimensions, optional raw sibling,
  and decoded detections; when indexing is enabled, supervisor pruning publishes
  `FramePruned`. Events are best-effort under backpressure; drops are counted
  rather than blocking.
- The only streaming-thread callback is the `pad-added` closure that links the
  video pad. It only links pads. No callback touches the disk or blocks. The
  metadata `appsink` has no signal callback; the supervisor pulls samples and
  writes sidecars while it polls the bus. Timestamp renames happen there too.
  Statistics sample element properties and count supervisor events in the same
  thread, and publish typed events with non-blocking `try_send`. The optional
  metrics HTTP listener, event consumer, and SQLite index writer are separate
  threads with bounded queues and never enter a media callback or block a
  supervisor. The optional SQLite index runs on its own thread so disk writes
  cannot delay the event consumer or camera threads. The optional HTTP query
  API listener and bounded connection workers are separate threads that open
  read-only SQLite connections; they never enter a media callback or block a
  supervisor or index writer.
- If the detector cannot be opened at startup (for example the Coral is not
  found), Pharus exits with a non-zero status and a clear message instead of
  retrying forever.
- SIGINT or SIGTERM stops every pipeline cleanly. The last JPEG is flushed.

Restarting one camera releases that pipeline's use of the shared Coral
device/context. That this does not disturb other cameras is checked in the
spike.

## 9. Configuration

```toml
[detector]
backend = "edgetpu"            # "edgetpu" | "cpu"
device = "usb"                 # edgetpu only: "usb" (default) | "pci"
model = "/models/ssd_mobilenet_v2_coco_quant_postprocess_edgetpu.tflite"
labels = "/models/coco_labels.txt"
input_width = 300
input_height = 300
output_order = "0:1:2:3"       # "locations:classes:scores:count" tensor indexes
score_threshold = 0.6          # rendered as a whole percentage for box filtering

[output]
root = "detections"
jpeg_quality = 85
naming = "counter"             # "counter" (default) or "timestamp"
# metadata = true              # optional; JSON sidecar next to each saved JPEG (default false)
# label_filter = ["person", "car"]  # optional; save only frames with these labels (default empty)
raw_frames = false             # optional; true also saves unannotated <stem>_raw.jpg frames
display = false
display_mode = "tiled"         # "tiled" (one window) or "windows"
display_sink = "ximagesink"
# display_columns = 2          # optional; defaults to a near-square grid
# max_files_per_camera = 5000  # optional; oldest frames are deleted first
# retention_days = 7           # optional; delete frames older than this
# cooldown_seconds = 2         # optional; minimum gap between saved frames

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60    # periodic per-camera stats logs; 0 disables

[metrics]
enabled = false              # Prometheus-style GET /metrics; default false
bind = "127.0.0.1:9100"      # loopback IP:PORT by default
event_queue_capacity = 256   # bounded daemon event channel; must be positive

[index]
enabled = false              # optional SQLite index of saved frames; default false
path = "pharus-index.sqlite3" # database file; created only when enabled

[api]
enabled = false              # optional read-only JSON query API; requires index.enabled
bind = "127.0.0.1:8080"      # loopback IP:PORT by default
max_connections = 16         # bounded concurrent connections/workers
request_timeout_ms = 2000    # request/response deadline in milliseconds
default_limit = 50           # GET /frames default page size
max_limit = 200              # GET /frames maximum page size
serve_images = false         # true serves indexed JPEGs at /frames/{id}/image and /raw
serve_ui = false             # true serves the embedded read-only web UI under /ui

[[cameras]]
id = "cam0"
uri = "rtsp://192.168.3.230:8556/stream1"   # prefer the camera's sub-stream
detect_fps = 2
width = 1024
height = 576

[[cameras]]
id = "demo"
uri = "file:///absolute/path/to/pharus/videos/crowded_city.mp4"
detect_fps = 2
width = 1280
height = 720
loop = true
```

Validation:

- camera IDs are unique and match `[A-Za-z0-9_-]+` (the ID is a directory name);
- `backend` is `edgetpu` or `cpu`; `device` is `usb` or `pci`, and is only
  allowed with `edgetpu`;
- the model and label files are readable and the output root is writable;
- `output_order` is `0:1:2:3` or `3:2:1:0`;
- `score_threshold` is in `(0, 1]` and maps to an integer percentage after
  rounding; do not rely on exact floating-point multiples of `0.01`;
- `detect_fps`, `width`, `height`, `input_width`, `input_height` are positive,
  and `jpeg_quality` is 1 to 100;
- `naming` is `counter` or `timestamp` and defaults to `counter`;
- `metadata` is a boolean and defaults to `false`; when true the detector's
  decoder mode must have a Rust metadata decoder;
- `label_filter` is a list of non-empty label strings and defaults to empty;
  each label must exist in the detector label file, and when non-empty the
  detector's decoder mode must have a Rust metadata decoder;
- `raw_frames` is a boolean and defaults to `false`; when true every kept frame
  also saves an unannotated `<stem>_raw.jpg` sibling and pairs its naming,
  sidecars, caps, and retention with the annotated frame;
- `display_mode` is `tiled` or `windows`, and `display_columns`,
  `max_files_per_camera`, `retention_days`, and `cooldown_seconds` are positive
  when set;
- `supervision.stats_interval_seconds` defaults to 60 and accepts a
  non-negative integer; `0` disables stats logging and its detection branch;
- `metrics.enabled` defaults to `false`; `metrics.bind` defaults to
  `127.0.0.1:9100` and must parse as an `IP:PORT` `SocketAddr`;
  `metrics.event_queue_capacity` defaults to 256 and must be positive; an
  enabled listener that cannot bind fails startup with the address in the
  error;
- `index.enabled` defaults to `false` and `index.path` defaults to
  `pharus-index.sqlite3`; the path must be non-empty and not a directory, and
  an enabled database that cannot be opened/initialized or has an unsupported
  schema version fails startup with the path; when enabled the detector decoder
  mode must have a Rust metadata decoder;
- `api.enabled` defaults to `false` and requires `index.enabled = true`;
  `api.bind` defaults to `127.0.0.1:8080` and must parse as an `IP:PORT`
  `SocketAddr`; `api.max_connections` is in `1..=256`,
  `api.request_timeout_ms` in `1..=60000`, `api.max_limit` in `1..=1000`,
  `api.default_limit` in `1..=api.max_limit`, `api.serve_images` defaults to
  `false`, and `api.serve_ui` defaults to `false` and requires
  `api.enabled = true` (and therefore `index.enabled = true`); an enabled
  listener that cannot bind fails startup with the address in the error, and
  `serve_images = true` with a missing/unusable directory `output.root` fails
  startup with the root path;
- `loop` is only allowed for `file://` URIs;
- every URI and path inserted into the pipeline template is parse-safe or
  passed through the tested quoting helper.

Example files: [`config/pharus.coral-usb.example.toml`](../../config/pharus.coral-usb.example.toml)
and [`config/pharus.demo-cpu.example.toml`](../../config/pharus.demo-cpu.example.toml).

## 10. Hardware and Backends

Summary of [ADR 0004](../adr/0004-detector-backends-and-hardware.md):

- **USB Coral** is the default and the Phase 1 target. It needs `libedgetpu` and
  a udev rule. It does not need the gasket/apex kernel driver, which only the
  PCIe/M.2 version uses.
- **PCI** is a one-value config change (`device = "pci"`), not a Phase 1 test
  target.
- **CPU** uses `tensor_filter framework=tensorflow-lite` with the non-EdgeTPU
  model file, because an EdgeTPU-compiled model cannot run on a CPU.
- Pharus does not use `pycoral`.

## 11. Runnable by a Stranger

- `config/pharus.demo-cpu.example.toml` runs the CPU backend on a `file://`
  video. No camera or Coral is needed.
- [`samples/README.md`](../../samples/README.md) lists the local model, label,
  and video names, their licenses, and the expected layout. The media itself
  is not committed.
- The [setup guide](../setup.md) covers Debian/Ubuntu, the Coral runtime, the
  patched NNStreamer build, and the RTSP demo.

## 12. Testing and Acceptance Criteria

### 12.1 Rust tests (no GStreamer needed)

- Config parsing and every validation rule.
- Template rendering: for a sample config, the rendered pipeline string equals
  an expected string (checks `threshold_percent`, `scores_index`,
  `file_pacing`, and paths), including a case with a space in a URI or path.
- Start index: empty directory gives `1`; directory with `frame00000041.jpg`
  gives `42`; timestamp and unrelated files are ignored.
- Naming: `naming` defaults to `counter`; `timestamp` renders the staging sink
  with `post-messages=true`; counter rendering is unchanged; unknown values are
  rejected.
- Metadata config and rendering: `metadata` defaults to `false`; enabling it
  adds the `appsink name=metadata_sink` branch and `post-messages=true` in
  both naming modes without changing locations, indexes, caps, or cooldown;
  invalid types are rejected; unsupported detector modes fail when enabled.
- Label filter config and rendering: `label_filter` defaults to empty; entries
  must be non-empty, exist in the label file, and use a supported decoder mode;
  enabling it adds the single detection appsink branch, stages pending frames in
  both naming modes, keeps gate/drawing/cooldown unchanged, and omits sink
  `max-files`; counter rename avoids existing frames and sidecars and skips
  sidecar-occupied numbers; pending files are ignored by pruning.
- Raw frame config and rendering: `raw_frames` defaults to `false`; enabling it
  adds the pre-overlay raw branch to `mux.sink_2`, keeps the score gate, picks
  annotated+raw tensors (or direct demux when ungated), and stages both pending
  names with completion messages without `max-files`; raw names parse back to
  annotated counter/timestamp identities, pair renames avoid frames/raw/sidecar
  collisions, pending cleanup covers raw staging, start-index scanning covers
  raw counters/sidecars, and caps/retention remove raw pairs and orphans with
  their sidecars while ignoring pending/unrelated files.
- Metadata decoding: SSD four-tensor decoding honors `output_order`, labels,
  threshold, score, and pixel/normalized boxes; YOLO decoding and NMS; JSON
  schema, UTC timestamp/unix time, sidecar naming, and no-overwrite behavior;
  PTS queue exact/nearest matching and bounds.
- Timestamp names: UTC formatting and parsing round-trip, nanosecond precision,
  collision suffixes, uniqueness when a name already exists, companion sidecar
  collision avoidance, and restart-safe renames that never overwrite.
- Pruning: the file cap keeps the newest counter or timestamp frames, retention
  removes only old managed frames (using the name time for timestamp files),
  matching sidecars are removed with their frames, unrelated and pending files
  (including unrelated/orphan JSON) are never touched, and caps span both
  naming styles.
- Cooldown: the save branch renders the configured `1/N` framerate while the
  detection branch keeps `detect_fps`.
- Tile layout: two cameras are side by side, larger counts use a near-square
  grid, and the rendered one-window pipeline has one sink.
- Statistics config and rendering: `supervision.stats_interval_seconds`
  defaults to 60 and 0 disables; enabled stats add `tensor_filter latency=1`,
  sink names, and the single detection appsink branch without adding
  `post-messages` or staging in plain counter mode; unsupported decoder modes
  keep native stats and skip the appsink.
- Statistics tracker and formatting: native/supervisor counter deltas, handler
  saved/rejected counts, detection totals, latency microseconds to
  milliseconds, queue peak, pruning accounting, counter resets, cumulative
  totals across pipeline restarts, required log fields, and `n/a` formatting.
- Events and metrics config/rendering: `[metrics]` defaults disabled, loopback
  bind, positive bounded capacity, invalid bind/capacity/type rejection, and
  unchanged pipeline/file/log behavior at defaults.
- Event model/channel: typed daemon events, bounded queue, non-blocking
  `try_send`, full and disconnected drop counting, slow-consumer non-blocking
  behavior, ordered consumer processing, and prompt/draining shutdown.
- Metrics formatting/endpoint: Prometheus text headers/counters per camera,
  camera label escaping, optional detection/latency omission, cumulative
  restart accumulation, event drop/request/process metrics, valid
  `GET /metrics`, 404/405/400/431 handling, slow-client isolation, clear bind
  failure, and graceful listener/worker shutdown.
- Index config/storage/service: `[index]` defaults disabled with the default
  path, rejects empty/directory paths and bad types, validates the detector
  decoder mode; schema creation/version checks, directory/corrupt database
  setup errors, transactional frame+detection round-trip, idempotent duplicate
  inserts, deletion cascades and raw filename matching, typed-event
  consumption, bounded queue non-blocking drops, and graceful drain/checkpoint.
- Pipeline index rendering: disabled renders unchanged; enabled adds one
  detection appsink branch, counter `post-messages=true`, and omits native
  `max-files` without changing counter locations, staging, or stats hooks.
- HTTP query API config/query/HTTP: `[api]` defaults disabled loopback with
  bounded workers/timeouts/limits and `serve_images = false`, rejects bad
  types/binds/limits and API-without-index, and parses all example configs;
  read-only SQLite queries filter by camera/label/time range, order
  deterministically, paginate with `has_more` and keyset cursors across
  ties/filters/pruned cursor rows (rejecting malformed, conflicting, and
  oversized cursors while preserving bounded offset paging), return full frame
  details with detections, and reject writes/unsupported schemas; HTTP
  endpoints return the JSON health/list/detail schemas with nullable
  `next_cursor`, reject unknown methods/routes/bad queries/malformed/oversized
  requests and limits with JSON errors, isolate slow clients, bound
  connections, fail clearly on bind, unusable index, or unusable image output
  root, and tolerate concurrent WAL writers; enabled image/raw routes serve
  only indexed managed JPEGs with image headers and bounded streaming, return
  JSON 404s for missing/pruned/stale rows and unsafe/symlink/sidecar/
  non-regular paths, reject query/method abuse, and return 404 with no
  filesystem access when disabled; API Prometheus series/labels/counters/
  summary, connection rejections, error accounting, disabled-metrics internal
  collection, and existing B4 output compatibility are covered.
- Web UI config/embedded serving/helpers: `[api] serve_ui` defaults to
  `false`, requires `api.enabled = true`, and all example configs parse;
  embedded asset allowlist/content types/CSP/nosniff headers, GET-only and
  no-query strictness, disabled UI returning 404 without filesystem or index
  access, unknown/traversal/non-allowlisted assets returning 404, bounded
  worker/timeout/shutdown behavior, no arbitrary file exposure, existing API
  metrics compatibility, and `/cameras` and `/labels` read-only ordering, empty
  results, method/query handling, and existing API endpoint compatibility are
  covered. Frontend URL/filter state,
  cursor pagination/URL state, latest saved-frame auto-refresh/no-overlap/
  hidden-pause/last-good-frame behavior, escaping, raw/overlay/image-error,
  empty, and error states are covered by frontend tests.
- Backoff schedule and reset.

### 12.2 Integration tests (GStreamer and NNStreamer, CPU backend)

- One camera on a clip with a known object produces at least one JPEG in its
  directory.
- **Identity test:** two cameras on two different clips (for example people in
  one and cars in the other) write only to their own directories, and each
  directory's frames show the right clip's content.
- One camera whose source disappears reconnects, and the other keeps writing.
- A restart continues the counter numbering without overwriting.
- A timestamp-mode pipeline writes UTC names through the real
  `GstMultiFileSink` message and a second run adds new unique names without
  changing the first run's files.
- A metadata-enabled CPU pipeline writes matching `.json` sidecars next to all
  saved frames in both naming modes; sidecars parse with the documented fields,
  timestamp names match the filename timestamp, restarts and counter/timestamp
  mode transitions preserve earlier JPEGs and sidecars, and default configs
  write no sidecars.
- Disk caps and retention remove expired/pruned sidecars with their frames and
  keep unrelated JSON files.
- A label-filtered CPU pipeline keeps only frames whose decoded detections
  contain an allowed label, discards non-matching staged frames without counter
  gaps or sidecars, works in both naming modes with metadata on and off,
  survives restarts and mode transitions without overwriting earlier frames,
  and respects retention/caps without touching unrelated JSON files.
- A raw-frames CPU pipeline writes matching annotated/raw pairs (gate on and
  off), pairs sidecars when metadata is on and writes none when off, applies
  label filters to pairs, survives restarts and counter/timestamp transitions
  without overwriting earlier pairs, and prunes expired/over-cap pairs and
  sidecars without touching unrelated files.
- A `loop = true` file source keeps producing frames after EOS.
- A stats-enabled CPU pipeline logs native rate/drop counters, saved frames,
  decoded detections, and inference latency, emits periodic lines at the
  configured interval plus a final line, keeps metadata sidecars off when
  metadata is false, and reports pruned frames separately without reducing
  saved counts.
- A metrics-enabled CPU daemon serves `GET /metrics` with cumulative per-camera
  B2 counters and `pharus_camera_up`, isolates slow clients, keeps stats logs
  suppressed when `stats_interval_seconds = 0`, stops the listener on SIGINT,
  and fails fast with a clear error if its configured bind address is occupied.
- A metrics-disabled config with a configured bind address never binds it and
  keeps files/logs unchanged.
- An API-enabled CPU daemon with the index enabled serves `/health`,
  filtered/paginated `/frames`, and `/frames/{id}` with detections for frames
  indexed during the run, shuts the listener down on SIGINT, and fails fast
  with clear errors when API is enabled without the index or when its bind
  address is occupied. A disabled API does not bind its configured address and
  leaves output unchanged. With `raw_frames = true`, `serve_images = true`, and
  `metrics.enabled = true`, a CPU daemon test additionally serves annotated and
  raw JPEGs matching disk, cursor-paginates through `/frames`, exposes
  `pharus_api_*` counters at `/metrics`, and stops both listeners on SIGINT.
- A UI-enabled CPU daemon with the index, API, UI, and optionally
  `serve_images = true`/`raw_frames = true` serves `/ui` HTML/assets with CSP
  and nosniff headers, answers `/cameras`, `/labels`, and latest
  `/frames?limit=1`, serves frames/images/raw through the existing routes, and
  stops cleanly on SIGINT.
- An index-enabled CPU daemon records saved frames (and raw siblings when
  enabled) with timestamps/dimensions/detections in SQLite across restarts,
  writes no sidecars when metadata is off, matches sidecar detections when
  metadata is on, removes rows for pruned frames under caps, keeps stats logs
  suppressed when `stats_interval_seconds = 0`, and leaves no database when
  disabled. An unusable index path fails startup with a clear path error.
- A camera supervisor publishes ordered typed lifecycle, saved-frame, detection,
  stats-update, and final-summary events through the bounded channel.
- The tiled display stays alive before cameras start with two inter-video
  channels; it skips when the `inter` plugin is unavailable.

### 12.3 Hardware validation (manual, USB Coral)

- Spike 0001 passes, or the fallback is chosen.
- Two or more RTSP cameras run for at least one hour without a crash.
- Frames contain the right boxes, and the frame and its boxes match (no
  lagging or missing overlay).

Validated on 2026-12-12: Spike 0001 passed; 1, 2, and 4 pipelines met the
latency budget; two RTSP cameras ran for 3602 s without a restart or error and
saved 14378 frames.

## 13. Milestones

Each milestone ends with something that runs. M0 through M5 are complete. M6
is complete except a redistributable demo clip: the setup guide, sample
instructions, final example configs, and README are in place. The demo media
stays local because large assets are not committed. Optional structured
detection metadata (roadmap C1/B1), label filters (roadmap A4), raw frames
(roadmap A6), per-camera statistics (roadmap B2), typed events (roadmap B3),
the Prometheus metrics endpoint (roadmap B4), the SQLite index (roadmap E1),
the read-only HTTP query API (roadmap E3) with its image-serving, API metrics,
cursor-pagination, totals, sorting, and range follow-ups, and the embedded
read-only web UI (roadmap E4) with detail deep-link context are implemented and
documented; the HTTP query API design is in
[ADR 0012](../adr/0012-http-query-api.md),
[ADR 0013](../adr/0013-api-images-metrics-cursors.md), and
[ADR 0015](../adr/0015-api-ui-follow-ups-and-proxy-boundary.md), and the web UI
design is in [ADR 0014](../adr/0014-web-ui.md). Metadata, label filters, raw frames,
metrics, the SQLite index, image serving, the HTTP query API, and the web UI
are opt-in features, while stats logs are on by default and can be disabled
with `supervision.stats_interval_seconds = 0`.

- **M0: Spec.** This RFC and the ADRs reviewed and approved.
- **M1: Spike 0001** on the USB Coral. D5, D5c, or D5b recorded in ADR 0001.
  Can run in parallel with M2 and M3. Only M5 depends on it.
- **M2: One camera, CPU backend, file source.** Config, template, supervisor
  loop without reconnect. First demo: a clip goes in, annotated JPEGs come out.
  Verifies the native chain (section 14, risks 2 to 4).
- **M3: One camera, USB Coral, RTSP.** Same slice with the `edgetpu` backend.
- **M4: Supervision.** Reconnect with backoff, stall detection, file looping,
  clean shutdown.
- **M5: Many cameras.** D5 (one pipeline per camera with the shared Coral
  device/context), D5c (with the upstream EdgeTPU shared-model patch), or D5b.
  The identity test passes with two cameras.
- **M6: Demo and polish.** README demo clip or GIF, setup guide, final example
  configs, ADRs moved to Accepted.

## 14. Risks and Open Questions

1. **Can several pipelines share the USB Coral, and does
   `shared-tensor-filter-key` actually share a model?** Resolved by Spike 0001.
   The stock EdgeTPU subplugin ignores the key, but the patched subplugin
   shares one model, context, and interpreter. Without the patch, separate
   interpreters can still share the device/context; the D5b fallback remains
   available. Confirming this needs the subplugin source or logs, not only
   `gst-inspect-1.0 tensor_filter`.
2. **`tensor_if` checks only the first score.** This is correct only if the
   model outputs detections sorted by score, highest first. Spike 0001 checked
   this on the real models, along with `compared-value-option` and
   `then-option=4`.
3. **Option strings for the model.** `option1` to `option5` of `tensor_decoder`
   and `output_order` must match the model's actual outputs. Pharus reads the
   order and quantization from the TFLite file; Spike 0001 confirmed the real
   tensors for the SSD and YOLOv5 models.
4. **Overlay timing in live pipelines.** `compositor` pairs the video with the
   overlay by timestamp, and `tensor_mux` pairs the detections with the
   annotated frame. Spike 0001 and the saved-frame tests confirmed that the
   overlay and frame match on the target. `compositor`'s `latency` and the
   queue sizes remain tunable.
5. **Disk growth.** Caps, age retention, and the save cooldown are optional and
   off by default. Keep `detect_fps` low and set limits when running unattended.
6. **Decode cost.** `videorate` runs after the decoder, so each camera is fully
   decoded at its native frame rate even when detecting at 2 fps. Use the
   camera's sub-stream. Hardware decoding is on the roadmap.
7. **Stretched frames.** The saved frame is scaled to the configured `width` and
   `height`. A wrong aspect ratio stretches the picture.
8. **Timestamp accuracy.** Timestamp names record the UTC time the finished
   JPEG was reported by `multifilesink`, not the camera exposure time. They lag
   capture by the pipeline latency and can lag more under a bus backlog.
   Counter names still use the file modification time for retention. Metadata
   sidecars use the same file-completion time in both modes; they are not a
   substitute for sensor timestamps.
8b. **Metadata tensor coupling.** Optional metadata mirrors the native
   decoder's tensor order, threshold, scaling, and NMS for each supported
   decoder mode. A new decoder mode needs a Rust decoder before
   `output.metadata = true` accepts it. Pairing relies on buffer PTS flowing
   from the detector through `tensor_mux` to `multifilesink`; a bounded exact/
   nearest PTS queue covers cooldown/gate skips, and the queue is cleared on
   loop seeks.
8c. **Label filter coupling and staging.** Optional label filters reuse the same
    Rust decoder and PTS pairing as metadata and share its supported decoder
    modes and startup validation. Filtering is frame-level: other labels stay
    drawn and in the sidecar. Rejected frames are written to a staging pending
    name by the native sink before the supervisor removes them; they never
    reach a final name or consume a counter number. A future streaming-thread
    label gate would need a native element or plugin and its own review.
8d. **Raw frame pairing and cost.** Optional raw frames add a second native JPEG
    branch before the overlay, paired through `tensor_mux`/`tensor_demux`. Raw
    mode always stages annotated and raw pending files and the supervisor pairs
    their PTS completion messages before finalizing/discarding both. This
    doubles JPEG encode/write work and disk bytes while enabled; caps and
    retention count annotated/raw pairs as one logical frame. An incomplete pair
    left by an abrupt exit is cleaned up as pending on the next start.
8e. **Statistics accuracy and coverage.** Stats logs are periodic counters;
    the optional metrics endpoint exposes the same cumulative B2 data. Inference
    latency comes from `tensor_filter`'s recent-10 average, queue depth is
    sampled, and native counters reset on pipeline rebuild so the supervisor
    accumulates deltas. Score-gated frames are not in `dropped` because
    `tensor_if` has no counter. Detection counts reuse the Rust decoder, require
    a supported decoder mode, and report `detections=n/a` (and omit the metrics
    series) otherwise; enabling stats adds one small tensor decode path per
    detect frame when supported. See
    [ADR 0009](../adr/0009-camera-statistics.md).
8f. **Event backpressure and metrics scope.** Events use a bounded
    `std::sync::mpsc::sync_channel` with non-blocking `try_send`; drops under a
    full queue or disconnected consumer are counted and exposed, never blocking
    supervisors. Metrics default off and loopback-only; bind failures fail
    startup. Metrics are in-memory cumulative per supervisor since process
    start and reset on daemon restart. The HTTP listener is intentionally small
    (GET only, no TLS/auth/keep-alive) and isolates slow/malformed clients with
    per-connection timeouts and bounded workers. See
    [ADR 0010](../adr/0010-events-and-metrics.md).
8g. **SQLite index scope and backpressure.** The optional index requires a
    supported Rust decoder mode and emits per-frame events in plain counter
    mode only while enabled. Forwarding uses a bounded queue and non-blocking
    `try_send`; full/disconnected drops are counted, so long disk stalls can
    leave index gaps. Rows cover frames saved while indexing is enabled (no
    sidecar backfill), persist across restarts with idempotent duplicates, and
    prune events remove rows for files deleted by caps/retention. Native
    `max-files` is omitted while indexing so the supervisor tracks removals.
    See [ADR 0011](../adr/0011-sqlite-index.md).
8h. **HTTP query API scope and exposure.** The E3 API is read-only,
    requires the SQLite index, defaults off and loopback-only, and has no
    TLS/auth. It uses separate read-only SQLite connections with busy timeouts
    and bounded worker threads, pages, and deadlines so slow clients and read
    contention do not block cameras or the index writer. Optional
    `api.serve_images = true` serves only indexed annotated/raw JPEGs resolved
    from the row and validated/canonicalized under `output.root` (no sidecars,
    arbitrary paths, or symlink escapes) in bounded chunks; it remains off by
    default. Offset paging stays bounded and opaque cursor keyset paging was
    added without changing existing fields; API metrics are additive
    `pharus_api_*` series on the existing Prometheus endpoint. There are no
    mutation endpoints or sidecar parsing. See
    [ADR 0012](../adr/0012-http-query-api.md) and
    [ADR 0013](../adr/0013-api-images-metrics-cursors.md).
8i. **Web UI scope and exposure.** The E4 UI is opt-in (`api.serve_ui =
    false` default, requires the API and index), served only under `/ui` from
    embedded allowlisted assets with same-origin CSP/nosniff headers, no
    external CDN/fonts/assets, and strict GET/no-query/hash routing. It is
    read-only and non-live: latest polling returns the newest saved index
    frame, not camera video, and images still require `api.serve_images =
    true` with path-safe serving. There is no TLS/auth, numbered pages,
    thumbnail/range serving, or live WebRTC/streaming; keep loopback or a
    trusted authenticated proxy. Native GStreamer WebRTC live viewing is
    deferred to roadmap F6 and needs its own design. See
    [ADR 0014](../adr/0014-web-ui.md).
9. **Coral ecosystem.** `libedgetpu` is community-maintained and `pycoral` has
   Python-version limits. Pharus avoids `pycoral`. The detector sits behind
   `tensor_filter` configuration, so another backend can replace it later.
10. **Install friction.** NNStreamer packaging varies by distribution. The
    [setup guide](../setup.md) records the steps that worked on the target.
11. **Looping a file with real-time pacing.** The supervisor uses a flushing
    seek on EOS. Re-check the `identity sync=true` pacing after GStreamer
    upgrades.
12. **Fallback reconnect and stream-id stamping.** Stock `streamiddemux` does
    not release one camera's src pad independently; it resets on READY. Stamping
    a stable stream-id from a pad probe is also unproven. If D5 fails, these
    become the critical path and need their own design and tests, not just the
    POC with one bug fixed.

## 15. Alternatives Considered

- **A Rust-side decoder and metadata files.** Parse the detector's tensors in
  Rust through an appsink and write JSON metadata. It gives structured data and
  unit-testable decoding. Originally deferred because the native chain only
  needed frames; now adopted as an opt-in metadata sidecar ([ADR 0006](../adr/0006-structured-detection-metadata.md)).
  JPEG encoding and writing stay native, and timestamp names still use
  `multifilesink` messages plus the rename handler.
- **Custom Rust GStreamer plugins (`roundrobin`, `streamrouter`).** An earlier
  draft shared one pipeline through custom mux and demux elements. Rejected for
  Phase 1: they add the riskiest code in the project to solve a fairness
  problem that does not appear at a few cameras and a few frames per second.
  Worth revisiting later as a generic, standalone crate.
- **`gst-launch-1.0` and systemd, no Rust.** Simple, but separate processes
  cannot share one detector instance, and there is no reconnect or stall
  handling. Rust is only the thin layer that fixes those.
- **Fix the Python POC.** The smallest fix for the bug, but this project's goals
  include Rust, a clean architecture, and a portfolio-quality result.
- **One pipeline for all cameras.** Kept as the fallback (D5b).
- **SQLite index from sidecars on demand.** Scanning JSON sidecars for each
  query requires `output.metadata = true` and does not cover frames saved
  without sidecars or deleted by pruning. The adopted design consumes typed
  events on a dedicated bounded writer thread and keeps metadata sidecars
  opt-in ([ADR 0011](../adr/0011-sqlite-index.md)).
- **Rust-native inference without NNStreamer** (TFLite bindings with the
  EdgeTPU delegate). A last resort if both topologies fail. Not planned.
- **Server-rendered UI, a separate UI listener, runtime filesystem assets, or
  an external restreamer.** Rejected for E4: embedded Preact/TypeScript/Vite
  assets served under `/ui` on the existing API listener keep `cargo build`
  Node-free, avoid runtime asset paths, and remain read-only/non-live. Native
  GStreamer WebRTC is the preferred future live direction over go2rtc or
  MediaMTX ([ADR 0014](../adr/0014-web-ui.md)).

## 16. References

- Frigate NVR documentation: https://docs.frigate.video/
- GStreamer documentation: https://gstreamer.freedesktop.org/documentation/
- NNStreamer: https://github.com/nnstreamer/nnstreamer
- gstreamer-rs: https://gitlab.freedesktop.org/gstreamer/gstreamer-rs
