<p align="center">
  <img src="docs/images/pharus-logo.svg" width="96" height="96" alt="Pharus logo">
</p>

# Pharus

Pharus watches one or more cameras (or video files), detects objects on a
shared Coral EdgeTPU, saves snapshots of the frames where something was found,
and lets you browse them in an embedded Web UI. GStreamer and NNStreamer do the
video work. A small Rust daemon handles config, builds and supervises one
pipeline per camera, serves the read-only Web UI and HTTP API, and exposes
optional metadata, filtering, tracking, and indexing features.

Pharus keeps a deliberately small feature set. Future ideas are listed in the
[roadmap](docs/roadmap.md).

![Pharus Web UI frames browser](docs/images/ui-frames.jpg)

## Web UI

The embedded Web UI is the main way to browse what Pharus saves. Enable the
index and API, and optionally image serving and the UI:

```toml
[index]
enabled = true
path = "pharus-index.sqlite3"

[api]
enabled = true
bind = "127.0.0.1:8080"
serve_images = true
serve_ui = true
```

Then open `http://127.0.0.1:8080/ui/`. The UI is read-only and shows saved
detection frames from the index, not live video. It includes filters, frame
detail with detections, a latest saved-frame view, and a read-only
configuration page.

![Frame detail with detections](docs/images/ui-frame-detail.jpg)

## What you get

- Embedded Web UI for filterable browsing of saved detection frames, frame
  detail with detections, a latest saved-frame view, and a read-only
  configuration page.
- One GStreamer/NNStreamer pipeline per camera, so a failing camera can
  reconnect without disturbing the others.
- USB Coral or CPU detection, with one Coral model shared across cameras
  through NNStreamer's patched `shared-tensor-filter-key` subplugin (until
  upstreamed). The CPU backend and plain video-file sources let you try it
  without hardware.
- Native detection, box drawing, score gating, JPEG encoding, and saving.
  Names default to counters (`frame00000001.jpg`); UTC timestamp names
  (`frame_20261213T161845.123456789Z.jpg`) are optional.
- Display defaults to one tiled window across cameras; per-camera windows are
  available as an option.
- Periodic and on-stop per-camera statistics for frames, drops, detections,
  latency, queue depth, and pruning.
- Optional features, all off by default so existing pipelines and output stay
  unchanged until you enable them:
  - JSON metadata sidecars, label filters, and unannotated raw-frame siblings.
  - File caps, age retention, and save cooldown.
  - Motion gating to skip inference on static scenes.
  - Per-camera object tracking with lifecycle events.
  - Typed daemon events and a Prometheus-style metrics endpoint.
  - A SQLite index and read-only HTTP API that power the Web UI.

| Validation | Result |
|---|---|
| 1, 2, and 4 pipelines at 5 fps on one Coral | Pass. 100% inferred; 4-pipeline median 18.4 ms, p95 35.7 ms, RSS 207.8 MiB |
| CPU backend, 1, 2, and 4 pipelines at 5 fps | 100% at 1 and 2; about 62.5% at 4. 4-pipeline median 318.3 ms |
| Two RTSP cameras for one hour | Pass. 7195 and 7183 frames at 2 fps; no restarts or errors |
| Four RTSP cameras for one hour | Pass. 7196, 7184, 7198, and 7198 frames at 2 fps; RSS 327.9 to 351.8 MiB; no restarts or errors |

Full method and tables are in the
[Coral benchmark notes](docs/spikes/0001-shared-inference-on-usb-coral.md).

## Quick start

The [setup guide](docs/setup.md) covers Debian/Ubuntu, Rust, GStreamer,
NNStreamer, the Coral runtime, and WSL2. Models, labels, and videos are local
assets; [`samples/README.md`](samples/README.md) lists the expected names and
licensing. Every option, default, and validation bound is in the
[configuration reference](docs/configuration.md).

CPU backend on a video file (no camera or Coral):

```bash
cp config/pharus.demo-cpu.example.toml config/pharus.toml
$EDITOR config/pharus.toml
cargo run --release -- config/pharus.toml
```

Coral backend on the RTSP loopback demo, in two terminals:

```bash
scripts/build-rtsp-test-launch
# terminal 1
cargo run --release --bin pharus-rtsp-server -- config/pharus.coral-rtsp-demo.example.toml
# terminal 2
cargo run --release -- config/pharus.coral-rtsp-demo.example.toml
```

To browse saved frames in the Web UI, enable the index, API, and UI in your
config and open `http://127.0.0.1:8080/ui/`; see [Web UI](#web-ui) for the
snippet and screenshots.

## How it works

```text
RTSP camera or video file
  -> decode -> rate limit -> detect (shared Coral or CPU)
  -> native score gate -> draw boxes -> JPEG -> <root>/<camera-id>/frameNNNNNNNN.jpg
                                               (+ .json sidecar, + _raw.jpg sibling)
```

- Media stays native: GStreamer and NNStreamer decode, detect, draw overlays,
  gate, encode, and write JPEGs. Rust reads config, builds pipelines, checks the
  detector at startup, finalizes/prunes files, and publishes events.
- Optional metadata, filters, stats, indexing, and tracking read only the small
  detector output tensors through one `appsink` branch. Rust never receives
  video frames or JPEG bytes.
- The display/raw branch runs at the source frame rate; detection and saved
  JPEGs run at `detect_fps` through separate `videorate` elements.
- Saved frames are staged as `frame_pending...` when a filter, timestamp naming,
  indexing, or raw-frame pairing needs a supervisor decision. Rejected staged
  frames never consume counter numbers or get sidecars or index rows.
- Typed daemon events travel through a bounded non-blocking channel. The Web
  UI, SQLite index, HTTP API, and optional metrics consume those events without
  blocking cameras or the media path.

<p align="center">
  <img src="docs/images/demo.gif" alt="Pharus saving annotated detection frames">
</p>

### Per-camera media pipeline

Solid arrows are always present; dashed arrows are optional or enabled by
configuration. When motion gating is disabled (the default), the `motiongate`
branch is absent and the save path keeps the original native
`tensor_if`/`tensor_demux` (or direct save) behavior.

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

## Feature configuration

All options and defaults are in [docs/configuration.md](docs/configuration.md).
The most common opt-ins:

| Feature | What it gives you | Enable with |
|---|---|---|
| Metadata sidecar | JSON with labels, scores, boxes, and UTC time next to each JPEG | `output.metadata = true` |
| Label filter | Save only frames that contain an allowed label | `output.label_filter = ["person", "car"]` |
| Raw frames | Unannotated `<stem>_raw.jpg` sibling for each kept frame | `output.raw_frames = true` |
| Disk safeguards | Per-camera cap, age retention, and save cooldown | `output.max_files_per_camera`, `retention_days`, `cooldown_seconds` |
| Statistics | Periodic and final per-camera log line | On by default every 60 s; `supervision.stats_interval_seconds = 0` disables |
| Motion gating | Skip detector inference when the scene is static | `[motion] enabled = true` |
| Object tracking | Stable per-camera track IDs and lifecycle events | `[tracking] enabled = true` |
| Metrics | Prometheus-style `GET /metrics` | `[metrics] enabled = true` |
| SQLite index | Searchable record of saved frames and detections | `[index] enabled = true` |
| HTTP query API | Read-only JSON/image API over the index | `[api] enabled = true` (requires index) |
| Web UI | Embedded read-only browser UI under `/ui` | `api.serve_ui = true` (requires API and index) |

Motion gating compares downscaled RGB luma frames before `tensor_filter` and
drops static frames while keeping the display/raw path live. Object tracking
matches decoded detections per camera by class and normalized box overlap and
emits ordered lifecycle events.

## Layout

```text
src/
  main.rs        # startup, detector preflight, signals
  config.rs      # TOML config and validation
  model.rs       # TFLite inspection and detector resolution
  pipeline.rs    # pipeline rendering, naming helpers, pruning
  camera.rs      # one supervisor thread per camera
  metadata.rs    # tensor decoding, sidecars, label filters, PTS pairing
  motion.rs      # optional motion diff and built-in motiongate element
  score_gate.rs  # built-in scoregate element for motion-enabled saves
  tracking.rs    # optional IoU object tracker and lifecycle types
  stats.rs       # per-camera counters and log formatting
  events.rs      # typed events and bounded non-blocking channel
  metrics.rs     # Prometheus formatting, store, and HTTP endpoint
  index.rs       # optional SQLite index and bounded writer
  api.rs         # optional read-only JSON/image/UI HTTP API
  ui.rs          # embedded web UI asset allowlist
  display.rs     # tiled display pipeline
  bin/pharus_rtsp_server.rs # local RTSP demo server
web/             # Preact + TypeScript + Vite UI source and committed dist
tests/           # CPU, Coral, RTSP, display, compositor, and lifecycle tests
config/          # example TOML files
docs/            # configuration, setup, deployment, roadmap, and design notes
```

## RTSP demo server

`pharus-rtsp-server` serves cameras from a Pharus TOML as local RTSP streams.
An `rtsp://` camera is served at that URI using its `video` file; a `file://`
camera starts at `[rtsp_server].base_port` with its camera ID as mount. Videos
loop by default.

```bash
scripts/build-rtsp-test-launch
cargo run --release --bin pharus-rtsp-server -- config/pharus.rtsp-demo.example.toml
# another terminal:
cargo run --release -- --display config/pharus.rtsp-demo.example.toml
```

The tool probes each stream and exits non-zero on failure. The build helper uses
system `gstreamer-rtsp-server` when available, otherwise it extracts Ubuntu
packages into `target/rtsp-tools`.

## Documentation

- [Configuration Reference](docs/configuration.md)
- [Setup Guide: Ubuntu and Debian](docs/setup.md)
- [Deployment Behind a Trusted Reverse Proxy](docs/deployment.md)
- [Roadmap: Possible Later](docs/roadmap.md)
- [Demo assets and licenses](samples/README.md)
- [Coral benchmark notes](docs/spikes/0001-shared-inference-on-usb-coral.md)
- [Shared EdgeTPU model patch notes](docs/contributions/nnstreamer-shared-edgetpu.md)

## Target environment

- GStreamer 1.20+ (validated with 1.28.2), including `gstreamer1.0-plugins-bad`
  for the tiled display's `inter` plugin.
- NNStreamer with the `edgetpu` subplugin (shared-model branch until upstreamed)
  and/or `tensorflow-lite` for the CPU backend.
- `libedgetpu` and a udev rule for USB Coral on Linux; on WSL2 use `usbipd-win`
  and [`scripts/coral-usbip`](scripts/coral-usbip).
- Rust toolchain (validated with 1.100.1), GStreamer development packages, and
  `pkg-config`.

Package names and versions are in the [setup guide](docs/setup.md).

## Known limitations

- Motion gating and tracking are global, opt-in, and not per-camera. Motion is
  luma-diff based, so small or low-contrast motion can be missed and lighting
  changes trigger it. Tracking is overlap-only, so fast motion or crossing
  same-class objects can start or swap tracks, and IDs are not persisted across
  daemon restarts.
- Metadata, label filters, indexing, and tracking require a supported decoder
  mode (`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, or `yolov10`). Label
  filtering is frame-level and does not hide other boxes in an annotated JPEG;
  boxes are drawn natively before Rust filtering.
- Raw frames double JPEG encode/write work and disk use; caps count annotated
  and raw files as one logical frame.
- Timestamp names and sidecars use file-completion UTC time, not camera exposure
  time, and can lag pipeline or supervisor latency.
- Disk limits and cooldown are optional and off by default. Without them every
  detection frame is kept.
- The tiled display needs the `inter` plugin; `ximagesink` is the working WSLg
  sink, and per-camera windows can overlap in `windows` mode.
- Statistics and metrics are periodic and cumulative per camera supervisor.
  Event pressure drops events and counts drops; index writes are best-effort
  under queue pressure and do not backfill older files.
- The HTTP API and UI are opt-in, read-only, loopback-default, and have no
  built-in TLS or authentication. They are not live video/WebRTC. Keep them
  local or follow the [deployment guide](docs/deployment.md). Image serving is
  opt-in and rejects sidecars and path escapes.
- Each camera decodes at its native frame rate even when detecting at 2 fps;
  use the camera's sub-stream. Saved frames are stretched to the configured
  `width` x `height`. The CPU backend is not enough for four 5 fps cameras on
  the benchmark machine.

## Warning: disk use

Safeguards are off by default. At 5 fps and ~100 KB per JPEG, one camera can use
about 40 GB/day in the worst case. Set `output.max_files_per_camera`,
`output.retention_days`, and `output.cooldown_seconds`, keep `detect_fps` low
(1–2 is plenty), and prune old folders by hand if running without limits. Raw
frames roughly double image bytes; the optional SQLite index also grows with
saved frames.
