# Setup Guide: Ubuntu and Debian

This guide builds Pharus, GStreamer, NNStreamer, and the Coral runtime on a
Debian-family system. It was validated on Ubuntu 26.04 with:

```text
GStreamer 1.28.2
NNStreamer 2.7.2 (built from the shared-EdgeTPU branch)
libedgetpu 16.0tf2.19.1-1.ubuntu24.04 (standard)
Rust 1.100.1 (asdf)
```

Ubuntu 24.04 should also work; install the matching GStreamer and development
packages. No camera is needed for the CPU demo, and no Coral is needed for the
CPU or file-source paths.

## 1. Build tools and Rust

```bash
sudo apt update
sudo apt install -y \
  build-essential pkg-config git curl ca-certificates \
  meson ninja-build clang-format-21
```

The project uses asdf for Rust. rustup is fine too; only `cargo` and `rustc`
need to be on `PATH`.

```bash
asdf plugin add rust https://github.com/asdf-community/asdf-rust.git
asdf install rust 1.100.1
asdf global rust 1.100.1
cargo --version
```

If you previously removed `~/.cargo/bin`, make sure `~/.asdf/shims` is on
`PATH`.

## 2. GStreamer and NNStreamer packages

```bash
sudo apt install -y \
  libglib2.0-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-libav
```

`gstreamer1.0-libav` provides the H.264 software decoder used by the example
videos. `gstreamer1.0-plugins-good` provides `qtdemux` and the RTSP client.
`gstreamer1.0-plugins-bad` provides the `inter` plugin (`intervideosink` and
`intervideosrc`) used by the default tiled display.

Ubuntu 26.04 does not ship NNStreamer packages, so build it from source. For
the shared Coral model path, use the patched branch described in
[the EdgeTPU contribution note](contributions/nnstreamer-shared-edgetpu.md).
The remaining NNStreamer build dependencies are:

```bash
sudo apt install -y \
  libgtest-dev libflatbuffers-dev libtensorflow-lite-dev
```

If `pkg-config --modversion tensorflow-lite` fails, create the small
`tensorflow-lite.pc` file exactly as `tools/docker/EdgeTpuBuild/Dockerfile`
does. Some Ubuntu packages omit it even though the library is installed.

Build and install NNStreamer:

```bash
git clone https://github.com/nnstreamer/nnstreamer.git
cd nnstreamer
git am /path/to/0001-Filter-EdgeTPU-Implement-shared-tensor-filter-key.patch
meson setup build -Denable-edgetpu=true -Dprefix=/usr
ninja -C build
meson test -C build unittest_edgetpu unittest_filter_shared_model unittest_filter_common
sudo ninja -C build install
sudo ldconfig
```

The new shared-model tests use `device_type=dummy`; only
`usbSameKeySharesModel` and `usbRestart` require a Coral and skip without one.
The older negative USB tests adapt to whether a device is present. If you do
not need the shared Coral model, a stock NNStreamer build with the
`tensorflow-lite` subplugin is enough for the CPU demo.

Check the installed plugin:

```bash
gst-inspect-1.0 tensor_filter | grep -E 'Version|shared-tensor-filter-key'
```

## 3. Coral USB runtime

The USB Coral needs only `libedgetpu`, not the gasket/apex kernel driver. The
packages below come from the community `feranick/libedgetpu` releases. The
Ubuntu 24.04 packages install and run on 26.04.

```bash
LIBEDGETPU_TAG=16.0TF2.19.1-1
LIBEDGETPU_VER=16.0tf2.19.1-1
curl -fSLO "https://github.com/feranick/libedgetpu/releases/download/${LIBEDGETPU_TAG}/libedgetpu1-std_${LIBEDGETPU_VER}.ubuntu24.04_amd64.deb"
curl -fSLO "https://github.com/feranick/libedgetpu/releases/download/${LIBEDGETPU_TAG}/libedgetpu-dev_${LIBEDGETPU_VER}.ubuntu24.04_amd64.deb"
sudo apt install ./*libedgetpu*.deb
```

The package installs a udev rule that gives the `plugdev` group access to the
Coral. Add yourself once, then log out and back in (or replug the device):

```bash
sudo usermod -aG plugdev "$USER"
```

A cold Coral appears as `1a6e:089a`; after `libedgetpu` uploads firmware it
re-enumerates as `18d1:9302`. Both IDs are in the udev rule.

### WSL2

Attach the device from Windows with `usbipd-win`:

```bash
scripts/coral-usbip --status
scripts/coral-usbip
scripts/coral-usbip --reset     # after a firmware upload or a stuck session
```

The script explains how to bind the device on Windows. Keep the daemon as the
only process using the Coral.

## 4. Build Pharus

From the repository root:

```bash
cargo build --release
```

The web UI's production assets are committed under `web/dist` and embedded in
the binary, so a normal `cargo build` needs no Node installation. Rebuild them
only after changing files under `web/`, with Node 22.12+ (24 or 26 also work):

```bash
npm --prefix web ci
npm --prefix web run build
npm --prefix web test
```

`web/package.json`, `web/package-lock.json`, TypeScript/Vite configuration, and
the Preact source stay in `web/`. The visible production files are the fixed
names `index.html`, `assets/app.js`, `assets/app.css`, and `favicon.svg`.

## 5. Get the demo assets

`models/` and `videos/` are intentionally not committed. Put the models, the
labels file, and one or more short MP4 clips in those directories. See
[`samples/README.md`](../samples/README.md) for the names and licenses.

For the CPU demo you need the plain TFLite model, not the `*_edgetpu.tflite`
file. For the Coral demo use an EdgeTPU-compiled model.

## 6. CPU demo on a file

Every TOML section, option, default, and validation bound is listed in the
[configuration reference](configuration.md).

```bash
cp config/pharus.demo-cpu.example.toml config/pharus.toml
$EDITOR config/pharus.toml          # set the video, model, and labels paths
cargo run --release -- config/pharus.toml
```

The daemon prints the detector preflight, the output directory, and (in counter
mode) the start index of each camera. With the example config and a valid clip:

```bash
find detections/demo -name 'frame*.jpg' | head
```

The same find command matches timestamp names such as
`frame_20261213T161845.123456789Z.jpg`. With `output.metadata = true`, each
saved JPEG also has a same-stem `.json` sidecar:

```bash
find detections/demo -name 'frame*.json' | head
```

With `output.label_filter = ["person", "car"]`, only frames whose decoded
detections include at least one listed label are kept. Matching frames use the
same counter/timestamp names and sidecar rules; rejected staging files are
removed and do not consume counter numbers.

With `output.raw_frames = true`, every kept frame also gets an unannotated
sibling `<stem>_raw.jpg` (for example `frame00000001_raw.jpg`), with a matching
`_raw.json` sidecar when `output.metadata = true`. Find them with:

```bash
find detections/demo -name 'frame*_raw.jpg' | head
```

Per-camera statistics are enabled by default and logged every 60 seconds and
when a pipeline stops or restarts. A line looks like:

```text
pharus[demo]: stats: frames_in=120 frames_out=10 dropped=110 detect_dropped=108 save_dropped=2 saved=8 rejected=0 detections=15 latency_ms=18.400 queue_max=3 pruned=0
```

Frames in/out and detect-rate drops come from the detection `videorate`;
save-rate/cooldown drops come from the save `videorate`; inference latency is
the `tensor_filter` average over the recent 10 inferences (`latency=1`);
queue depth is sampled from the queues. Saved/rejected frames and detections
are counted by the camera supervisor using the same detection `appsink` branch
when the detector decoder mode is supported. Frames with no decoded detections
are rejected in this path for non-gated detectors (for example YOLO), just as
the native score gate drops them for SSD models. No sidecars are written unless
`output.metadata = true`. Counters are cumulative since the camera supervisor
started and survive pipeline restarts; `dropped` is detect-rate drops plus
save-rate drops plus supervisor rejections (label-filter and empty-detection
rejections; score-gated frames are not counted because `tensor_if` has no
counter), saved frames count annotated/raw pairs once, and `pruned` counts
cap/retention deletions without reducing `saved`.
Set `[supervision] stats_interval_seconds = 0` to disable stats logging and
its detection branch. Unsupported decoder modes log `detections=n/a`.

The CPU backend is slower than the Coral. Start with `detect_fps = 1` or `2`.

## 7. RTSP demo without cameras

`pharus-rtsp-server` serves the videos from a Pharus TOML as local RTSP
streams. Build the small `gst-rtsp-server` helper once:

```bash
scripts/build-rtsp-test-launch
```

Use the same TOML for the server and the daemon, in two terminals:

```bash
cp config/pharus.rtsp-demo.example.toml /tmp/pharus-demo.toml
$EDITOR /tmp/pharus-demo.toml       # set the videos, model, and labels

# terminal 1
cargo run --release --bin pharus-rtsp-server -- /tmp/pharus-demo.toml

# terminal 2
cargo run --release -- --display /tmp/pharus-demo.toml
```

The server probes every stream and exits non-zero if a source fails. The
daemon draws the boxes and saves frames under `detections/<camera-id>/`. The
default `display_mode = "tiled"` puts every camera in one window through the
`inter` plugin. On WSLg use `ximagesink`; `xvimagesink` fails Xv
initialisation, and `autovideosink` may select a sink with awkward window
handling. If the `inter` plugin is missing, Pharus falls back to per-camera
windows; set `display_mode = "windows"` to choose that path explicitly.

For the same demo on the Coral, start from
`config/pharus.coral-rtsp-demo.example.toml`.

### Metadata sidecars, label filters, raw frames, and disk safeguards

Saved-frame names default to counters (`frame%08d.jpg`). Set `naming`,
`metadata`, `label_filter`, `raw_frames`, and the optional safeguards to bound
the detection frames and save structured metadata:

```toml
[output]
naming = "counter"           # or "timestamp"
metadata = false             # true writes a JSON sidecar next to each JPEG
label_filter = ["person", "car"]  # optional; save only frames with these labels
raw_frames = false           # true also saves unannotated <stem>_raw.jpg frames
max_files_per_camera = 5000  # delete the oldest frame when a camera exceeds this
retention_days = 7           # delete frames older than this
cooldown_seconds = 2         # keep at least this many seconds between saves
```

Counter mode keeps the existing behavior, including the start index after a
restart. `naming = "timestamp"` writes names such as
`frame_20261213T161845.123456789Z.jpg`: UTC, sortable, with nine fractional
digits. The supervisor renames each completed `frame_pendingNNNNNNNN.jpg` after
`multifilesink` reports it, so the stamp is the file-completion time, not the
camera exposure time. It lags capture by the pipeline latency (decode, detect,
overlay, JPEG, write) and can lag more under a backlog. If a name already
exists, `_1`, `_2`, and so on are appended instead of overwriting it. Stale
pending files are removed at startup.

With `metadata = true`, every saved frame gets a `<jpeg-stem>.json` sidecar in
the same directory, in both counter and timestamp naming modes. The JSON
contains `camera_id`, `filename`, a UTC `timestamp` with nanoseconds,
`timestamp_unix_ns`, `width`, `height`, and `detections`. Each detection has
`label`, `class_id`, `score`, a pixel `box` (`x`, `y`, `width`, `height`), and
a `normalized_box` (`xmin`, `ymin`, `xmax`, `ymax`). In timestamp mode the
sidecar timestamp matches the timestamp in the JPEG filename. Sidecars are
never overwritten: counter start indexing includes existing counter sidecars,
timestamp renaming treats an existing companion `.json` as a collision, and
pruning removes a frame's matching sidecar with it. Unrelated JSON files are
never touched. Metadata defaults to `false`, so existing output is unchanged
unless enabled. Decoding uses an `appsink` on the detector output and supports
`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, and `yolov10`; other detector
decoder modes are rejected at startup when metadata is enabled. See
[ADR 0006](adr/0006-structured-detection-metadata.md) for the tensor details.

With `label_filter` unset (the default), output is unchanged. When it is set,
every label must exist in the detector's label file and the detector decoder
mode must be one of the Rust-supported modes (`mobilenet-ssd-postprocess`,
`yolov5`, `yolov8`, `yolov10`); unknown labels and unsupported modes fail at
startup. The native score gate, box drawing, JPEG encoding, and sink stay in
place. Filtered modes write `frame_pendingNNNNNNNN.jpg` staging files and the
supervisor renames accepted frames to collision-safe counter or timestamp names
and deletes rejected pending files. Rejected frames do not consume counter
numbers and get no sidecars. Pending files are removed at startup when either
timestamp naming or label filtering is active. Label filtering is frame-level:
a saved frame still shows and lists every detection at or above the threshold.
See [ADR 0007](adr/0007-label-filters.md).

With `raw_frames = true`, the camera pipeline adds a native raw branch before
the overlay and uses `tensor_mux`/`tensor_demux` to keep the raw and annotated
frames paired through the same score gate, save rate/cooldown, and label
filter. Both multifilesinks write pending staging files; the supervisor pairs
their PTS completion messages, renames both together with the same counter or
UTC timestamp stem (raw uses the `_raw` suffix), and discards both if a label
filter rejects the frame. Metadata sidecars are written for both when enabled.
Caps and retention count annotated/raw pairs as one logical frame and remove
both JPEGs and both sidecars together. See [ADR 0008](adr/0008-raw-frames.md).

The file and age limits default to unlimited; the cooldown is off by default.
Limits are applied at startup, while streaming, and again when a camera stops,
so they also cover files from earlier runs and both naming styles. Retention
uses the timestamp in the name for timestamp files and the modification time
for counter files. Caps and retention count frames, not sidecars, and delete
each removed frame's matching `.json` sidecar. Stats logs report the number of
pruned frames separately and keep cumulative `saved` counts unchanged.

#### Optional motion gating (C2)

Motion gating skips detector inference while a scene is static. It is disabled
by default; add an opt-in `[motion]` table with `enabled = true` to enable it:

```toml
[motion]
enabled = true                # default false; true enables the built-in motion gate
analysis_width = 64           # downscaled luma width, 8..=320
analysis_height = 48          # downscaled luma height, 8..=320
pixel_threshold = 25          # changed-pixel luma delta, 1..=255
min_changed_ratio = 0.02      # changed pixel fraction, 0.0..=1.0
hold_seconds = 2.0            # keep detector active after motion, 0..=300
evaluation_interval_ms = 0    # min PTS between diffs; 0 = every detect frame
```

When enabled, a small built-in Rust GStreamer element (`motiongate`) is placed
on the detection branch after the detection `videorate` and before
`videoscale`/`tensor_converter`/`tensor_filter`. It center-samples each RGB frame
into a downscaled luma image (luma is ~3x cheaper than RGB, matches visible
brightness/edge changes, and is more tolerant of chroma noise; the original RGB
frame still goes to the detector unchanged), compares it with the previous
analysis frame (`abs_diff >= pixel_threshold`), and triggers when at least
`max(1, ceil(min_changed_ratio * pixels))` pixels changed. Triggered frames pass
through unchanged; skipped frames are dropped before inference so `tensor_filter`
is not invoked. `hold_seconds` keeps the detector active after the last motion
to avoid churn and catch slow movement; `evaluation_interval_ms` can reduce diff
work at the cost of delayed detection. The first frame, caps/dimension changes,
and seek/discontinuity reset the baseline and are skipped deterministically.
The README's "How motion gating works" section and [ADR 0016](adr/0016-motion-gating.md)
explain the full decision flow and tradeoffs.

The raw/display video path stays live at the source rate, and a static source
still reaches EOS cleanly. Skipped frames produce no detector inference, JPEGs,
sidecars, raw siblings, index rows, or saved-frame events. When motion triggers,
all existing behavior applies: score gate (implemented with a built-in
`scoregate` element on motion-enabled save paths), overlay, metadata, label
filters, raw pairing, naming/collisions, cooldowns, caps/retention, stats,
events, and indexing. The configuration is global to the daemon; per-camera
overrides are not implemented. Missing/failed built-in element registration
fails startup clearly when motion gating is enabled. Disabled motion gating
leaves rendered pipelines, output, logs, and metrics unchanged. See
[ADR 0016](adr/0016-motion-gating.md) for the design, liveness reasoning, and
limitations (small objects below the analysis grid, lighting changes, and scene
cuts).

With motion gating enabled, stats lines add
`motion_evaluated=N motion_triggered=N motion_skipped=N`, and the optional
metrics endpoint adds `pharus_camera_motion_evaluated_total`,
`pharus_camera_motion_triggered_total`, and
`pharus_camera_motion_skipped_total` for those cameras. The fields/series are
omitted when no motion gate is present. On a static source, `motion_triggered=0`
and `latency_ms=n/a` show that the detector was not invoked.

#### Optional object tracking (C3)

Object tracking correlates decoded detections over time per camera into stable
monotonic track IDs and lifecycle events. It is disabled by default; add an
opt-in `[tracking]` table with `enabled = true`:

```toml
[tracking]
enabled = false               # default false; disabled pipelines/output are unchanged
iou_threshold = 0.3           # match when normalized box IoU >= threshold, (0, 1]
max_age = 5                   # consecutive missed detection frames tolerated (0..=1000)
min_hits = 2                  # matched detection frames required to confirm (1..=1000)
max_tracks = 64               # bounded active tracks per camera (1..=1024)
```

The tracker is a small dependency-free Rust online tracker in `src/tracking.rs`.
For each processed detection frame it builds candidate pairs between active
tracks and detections with the same `class_id` whose normalized box IoU is at
least `iou_threshold`, sorts deterministically by descending IoU, score, track
ID, and detection index, and greedily assigns one-to-one matches. New unmatched
detections start tentative tracks (subject to `max_tracks`) with the next
monotonic ID; when the cap is reached they are counted as `dropped` without
events. Matched tracks keep the highest-score (best) detection and its PTS.
Tracks move through `tentative`, `confirmed`, `lost`, and `ended` states and
emit ordered typed `TrackLifecycle` events (`Started`, `Updated`, `Confirmed`,
`Lost`, `Ended` with `Timeout`, `Unconfirmed`, `Reset`, or `Stopped` reasons)
on the existing bounded non-blocking event channel. Class changes start a new
track; label text is refreshed from the latest matched detection; duplicate
overlapping same-class detections are not merged.

Tracking reuses the C1 `appsink`/`MetadataCollector` decoder path and enables
that branch even when metadata, label filters, stats, and indexing are off.
The detector must use a supported Rust decoder mode (`mobilenet-ssd-postprocess`,
`yolov5`, `yolov8`, or `yolov10`); unsupported modes fail clearly at startup.
Tracking does not change saved frames, names, sidecars, raw pairing, label
filters, cooldowns, caps, retention, stats cadence, SQLite index rows, API
responses, or the web UI. Disabled tracking leaves all existing behavior
unchanged.

Track aging uses processed detection frames, not wall-clock time: empty
detection frames count as missed, while motion-gated skipped frames produce no
detector buffers and therefore never age or end tracks. A long static period
can keep a lost track active until the next detection frame or pipeline stop.
Pipeline loop seeks, restarts, EOS/shutdown, and PTS rewinds end active tracks
deterministically (`Reset`/`Stopped`) while preserving monotonic IDs and
cumulative counts across restarts within a supervisor. A daemon restart starts
IDs from 1 again.

When tracking is enabled, stats lines append
`tracking_active=N tracking_started=N tracking_ended=N tracking_dropped=N`,
and the optional metrics endpoint adds `pharus_camera_tracks_active` plus
`pharus_camera_tracks_started_total`, `pharus_camera_tracks_ended_total`, and
`pharus_camera_tracks_dropped_total` for those cameras. The fields/series are
omitted when tracking is disabled. See
[ADR 0017](adr/0017-object-tracking.md) for the algorithm, lifecycle ordering,
motion-gating interaction, and limitations (IoU-only ID swaps, duplicates,
global config, and no persisted track history). Tracking stays on the existing
event/stats/metrics boundary; sidecars, index, API, and UI schemas are
unchanged.

Add the statistics interval to the supervision table:

```toml
[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60    # periodic per-camera stats logs; 0 disables
```

The default is 60 seconds. The final summary is also emitted when a camera
reaches EOS, stops, or restarts, so short runs still produce one stats line.

### Events and metrics endpoint

Camera supervisors publish typed events through a bounded non-blocking channel.
The default capacity is 256 events; when the queue is full or the consumer is
disconnected, events are dropped and counted instead of blocking pipelines.
The daemon's consumer updates in-memory metrics state in order. Event logs stay
quiet; existing `pharus[camera]: stats:` lines are unchanged.

Enable the optional Prometheus-style endpoint explicitly:

```toml
[metrics]
enabled = true                # default false; no socket is bound when false
bind = "127.0.0.1:9100"      # loopback IP:PORT by default
event_queue_capacity = 256    # bounded event queue; positive
```

With metrics enabled, scrape it from another terminal:

```bash
curl http://127.0.0.1:9100/metrics
```

`GET /metrics` returns Prometheus text format with per-camera B2 counters
(`pharus_camera_frames_in_total`, `pharus_camera_saved_total`,
`pharus_camera_dropped_total`, detections when available, inference latency,
queue peak, pruned frames, and so on), camera health (`pharus_camera_up`,
`pharus_camera_restarts_total`, `pharus_camera_errors_total`), event queue
published/dropped counters, process uptime/RSS/build metrics, and additive
fixed-label API metrics (`pharus_api_requests_total{route,status}`,
`pharus_api_active_connections`, `pharus_api_connection_rejections_total`,
`pharus_api_query_errors_total`, `pharus_api_internal_errors_total`, and
`pharus_api_query_duration_seconds_sum`/`_count`). API counters are collected
even when metrics are disabled internally, but only an enabled `/metrics`
listener exposes them; existing metric names and semantics are unchanged.
Unknown routes return 404, non-GET methods return 405, and malformed or slow
clients are timed out per connection without touching camera pipelines. An
invalid `bind` fails config validation; an enabled listener that cannot bind
exits at startup with the address in the error.

Metrics are cumulative since each camera supervisor started and survive
pipeline restarts; a daemon restart resets them. Enabling metrics samples B2
stats about once per second, so the endpoint has useful values even if
`stats_interval_seconds = 60`. If `supervision.stats_interval_seconds = 0`,
stats log lines stay disabled, but enabling metrics turns on the stats
collection hooks (`tensor_filter latency=1`, sink names, and the detection
appsink when supported) needed for the counters. With metrics off (the
default), the pipeline, output, and logs are unchanged. See
[ADR 0010](adr/0010-events-and-metrics.md) for the metric/event schema and
tradeoffs.

#### Viewing metrics with Prometheus and Grafana

For a local Prometheus and Grafana stack, start Pharus with `[metrics] enabled =
true` (default `bind = "127.0.0.1:9100"`), then run the optional compose file
from the repository root:

```bash
docker compose -f docker-compose.observability.yml up -d
```

- Prometheus UI: `http://127.0.0.1:9090` (the `pharus` scrape target is
  `127.0.0.1:9100` every 15 seconds).
- Grafana UI: `http://127.0.0.1:3000` (initial login `admin` / `admin`). The
  Prometheus datasource and a `Pharus` overview dashboard are provisioned
  automatically.

Both containers use `network_mode: host` and bind their UIs to loopback so they
can reach Pharus's default loopback metrics port on Linux/WSL2 without exposing
the endpoint on a public interface. If Docker host networking is not available
(for example Docker Desktop on macOS), run Prometheus natively instead. Stop
the stack with:

```bash
docker compose -f docker-compose.observability.yml down
```

### Optional SQLite index

The optional E1 index records saved frames and decoded detections for queries
without scanning JPEGs or JSON sidecars. It is disabled by default and creates
no database unless enabled:

```toml
[index]
enabled = true
path = "pharus-index.sqlite3"   # parent directories are created when needed
```

The index requires one of the supported Rust detector decoder modes
(`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, or `yolov10`). It works with
`output.metadata = false` and writes no sidecars; when metadata is also on, the
indexed detections match the sidecar detections. Frames and optional raw
siblings are stored in `frames`, and their detections in `detections`
(`label`, `class_id`, `score`, pixel box, and normalized box). Rows persist
across daemon restarts and duplicate `(camera_id, filename)` inserts are
ignored.

The daemon's event consumer forwards `FrameSaved` and `FramePruned` events to a
separate bounded 256-event index queue with non-blocking `try_send`; a dedicated
`pharus-index` thread owns the SQLite connection. A full queue or disconnected
worker counts drops instead of blocking cameras. With indexing enabled, counter
mode adds sink completion messages, omits native `max-files` so supervisor
pruning emits `FramePruned`, and removes the corresponding rows when caps or
retention prune files. Label-filtered-out frames are not indexed. If
`supervision.stats_interval_seconds = 0`, stats logs stay disabled while the
detection collector and completion messages needed by the index remain active.
An unusable path, a corrupt database, or an unsupported schema version fails
startup with the path in the error. Query the index with any SQLite client:

```bash
sqlite3 pharus-index.sqlite3 \
  "SELECT camera_id, filename, timestamp FROM frames ORDER BY timestamp_unix_ns DESC LIMIT 10;"
sqlite3 pharus-index.sqlite3 \
  "SELECT f.camera_id, f.filename, d.label, d.score FROM detections d JOIN frames f ON f.id = d.frame_id WHERE d.label = 'person' ORDER BY f.timestamp_unix_ns DESC LIMIT 10;"
```

See [ADR 0011](adr/0011-sqlite-index.md) for the schema and tradeoffs.

### Optional HTTP query API

The optional E3 API serves read-only JSON queries over the SQLite index. It is
disabled by default and requires the index to be enabled:

```toml
[index]
enabled = true
path = "pharus-index.sqlite3"

[api]
enabled = true                 # default false; requires index.enabled = true
bind = "127.0.0.1:8080"        # loopback IP:PORT by default
max_connections = 16           # bounded concurrent workers (1..=256)
request_timeout_ms = 2000      # request/response deadline (1..=60000 ms)
default_limit = 50             # GET /frames default page size
max_limit = 200                # GET /frames maximum page size (1..=1000)
serve_images = false           # true serves indexed JPEGs at /frames/{id}/image and /raw
serve_ui = false               # true serves embedded read-only UI under /ui (requires api.enabled)
```

Start Pharus with both enabled, then query from another terminal:

```bash
curl http://127.0.0.1:8080/health
curl 'http://127.0.0.1:8080/frames?limit=10'
curl 'http://127.0.0.1:8080/frames?camera=demo&label=person&limit=20&offset=0'
curl 'http://127.0.0.1:8080/frames?camera=demo&limit=10&cursor=v1.<opaque-token>'
curl 'http://127.0.0.1:8080/frames?sort=oldest&include_total=true&limit=20'
curl 'http://127.0.0.1:8080/frames?from_unix_ns=1700000000000000000&to_unix_ns=1700000001000000000'
curl http://127.0.0.1:8080/frames/1
curl 'http://127.0.0.1:8080/frames/1/neighbors?camera=demo&sort=newest'
curl -o frame.jpg http://127.0.0.1:8080/frames/1/image   # requires serve_images = true
curl -H 'Range: bytes=0-1023' -o frame.part.jpg http://127.0.0.1:8080/frames/1/image
curl -o frame_raw.jpg http://127.0.0.1:8080/frames/1/raw # requires serve_images = true
curl http://127.0.0.1:8080/cameras                       # UI filter helper
curl http://127.0.0.1:8080/labels                        # UI filter helper
```

Endpoints and behavior:

- `GET /health` returns
  `{"status":"ok","version":"...","frames":N,"detections":M}` using read-only
  index counts.
- `GET /frames` returns frame summaries ordered newest first
  (`timestamp_unix_ns DESC, camera_id ASC, filename ASC`) by default with
  fields `id`, `camera_id`, `filename`, `raw_filename`, `timestamp`,
  `timestamp_unix_ns`, `width`, `height`, and `detection_count`, plus `limit`,
  `offset`, `count`, `has_more`, and nullable `next_cursor` (a string when
  `has_more` is true, otherwise `null`). Optional parameters are `camera`
  (exact), `label` (frames with at least one detection with that exact label),
  inclusive `from_unix_ns`/`to_unix_ns`, `limit` (`1..=max_limit`), either
  `offset` (`0..=1000000`) or an opaque `cursor` (mutually exclusive with
  `offset`), `sort=newest|oldest` (default `newest`; `oldest` uses
  `timestamp_unix_ns ASC, camera_id ASC, filename ASC`), and
  `include_total=true|false` (default `false`; when true the response adds a
  `total` filtered count independent of paging). Cursors are versioned base64url
  strings: `v1....` for the default newest ordering and `v2....` for oldest;
  malformed/oversized/mismatched-sort cursors and supplying both cursor and
  offset return `400`. Cursor pages tolerate ties and a pruned cursor row; reuse
  the same filters and sort on every page. Unknown, duplicate, empty, or
  malformed parameters return `400`.
- `GET /frames/{id}` returns one frame with its `detections` array (label,
  class_id, score, `box`, `normalized_box`), or `404` if missing.
- `GET /frames/{id}/neighbors` reconstructs detail context using optional
  `camera`, `label`, `from_unix_ns`, `to_unix_ns`, and `sort` parameters and
  returns `{id, in_result, position, total, previous, next}` where
  `previous`/`next` are adjacent frame summaries in the filtered ordering and
  `position` is one-based (or `null` when the frame is excluded by filters).
  Paging parameters and unknown query values return `400`; missing ids return
  `404`.
- `GET /cameras` returns `{"cameras":[{camera_id, frame_count,
  latest_timestamp, latest_timestamp_unix_ns}, ...]}` ordered by camera ID;
  `GET /labels` returns distinct indexed `{"labels":[...]}` ordered
  alphabetically. Both are read-only, GET-only, reject query parameters, and
  return empty arrays for an empty index.
- `GET /config` returns `{"config":{...}}` with the effective daemon
  configuration (all sections plus cameras, defaults applied). It is
  read-only, GET-only, rejects query parameters, and includes configured paths
  and camera URIs (including any embedded RTSP credentials), so protect it
  with the same loopback/authenticated-proxy boundary as the rest of the API.
- With `api.serve_images = true`, `GET /frames/{id}/image` serves the indexed
  annotated JPEG and `GET /frames/{id}/raw` serves its indexed raw sibling
  (`404` when the row has no raw sibling). With the default `false`, both
  routes return `404` without SQLite or filesystem access. Enabled image routes
  accept only `GET` with no query parameters; paths are resolved from the
  SQLite row and validated as safe single path components matching managed
  frame/raw names, then canonicalized under `output.root` with symlink,
  traversal, sidecar, arbitrary-file, and non-regular-file rejection. Success
  uses `Content-Type: image/jpeg`, `Content-Length`, `Accept-Ranges: bytes`,
  `X-Content-Type-Options: nosniff`, and `Connection: close`, streaming in
  bounded 64 KiB chunks with request-timeout and shutdown checks. A single
  `Range: bytes=...` header returns `206 Partial Content` with `Content-Range`;
  unsatisfiable ranges return `416` with `Content-Range: bytes */total` and
  `range_not_satisfiable`, while malformed/duplicate/multi-range headers return
  `400 invalid_range`. Missing, pruned, stale, or unsafe rows/files return
  clear JSON `404` errors. An unusable `output.root` fails startup when image
  serving is enabled.
- All JSON responses use `Content-Type: application/json; charset=utf-8`.
  Errors use `{"error":{"code":"...","message":"..."}}`: `400` for malformed
  requests, invalid queries/ids, or invalid ranges; `404` for unknown
  routes/frames; `405` with `Allow: GET` for non-GET methods; `408` for request
  timeouts; `416` for unsatisfiable image ranges; `431` for oversized headers;
  and `500` for internal query failures.
- API workers open separate read-only SQLite connections with a five-second
  busy timeout and `PRAGMA query_only = ON`, so queries work concurrently with
  the E1 WAL writer and cannot modify the index. Queries are parameterized and
  bounded by `limit`/`max_limit`, `max_connections`, and request timeouts; slow
  clients occupy only their own worker. The API starts after the index is
  created and fails startup clearly on an unusable index, an unusable image
  output root when enabled, or an occupied bind address. On SIGINT/SIGTERM the
  API listener is stopped before the index writer is stopped. API requests are
  counted in fixed-label `pharus_api_*` Prometheus metrics exposed by the
  separate metrics endpoint, whether or not `metrics.enabled` is true.

The API is read-only: there are no mutation endpoints and no sidecar parsing or
backfill. Image serving is opt-in and exposes only indexed managed JPEGs on
disk. It has no built-in TLS, authentication, authorization, CORS, keep-alive,
compression, or generated thumbnails; the default bind is loopback, so keep it
local or place it behind a trusted authenticated TLS reverse proxy as
documented in [`docs/deployment.md`](deployment.md), and remember that
filesystem permissions plus `output.root` are part of the security boundary.
API counters are in-memory and reset on daemon restart. Existing fixed-label
`pharus_api_*` series remain; additive `206`/`416` status labels cover ranges,
and helper/UI requests use the existing `unknown` route label. See
[ADR 0012](adr/0012-http-query-api.md),
[ADR 0013](adr/0013-api-images-metrics-cursors.md), and
[ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md) for the schemas,
security limits, and tradeoffs.

### Optional embedded web UI

The E4 web UI is opt-in and served only by the existing API listener. Enable
the index, API, and UI (and `serve_images` if you want frame images/raw):

```toml
[index]
enabled = true
path = "pharus-index.sqlite3"

[api]
enabled = true
bind = "127.0.0.1:8080"
serve_images = true           # optional; needed for frame/raw images
serve_ui = true               # default false; requires api.enabled + index
```

Start Pharus with that config and open:

```text
http://127.0.0.1:8080/ui/
http://127.0.0.1:8080/ui/#/frames/1
http://127.0.0.1:8080/ui/#/latest
```

The UI is a Preact + TypeScript + Vite static bundle committed under
`web/dist` and embedded in the binary through an explicit allowlist in
`src/ui.rs`; normal `cargo build` needs no Node. It provides:

- a dark-first app shell with the Bounding-Box Beacon mark, Pharus identity,
  `/health` status badge/version and frame/detection totals, and persisted
  light/dark themes via CSS custom properties and system fonts;
- a frames browser filtering by camera, label, segmented UTC presets or custom
  from/to UTC inputs (`YYYY-MM-DD HH:MM:SS UTC` or `YYYY-MM-DDTHH:MM:SS`),
  newest/oldest sorting, and page size, with honest filtered totals; responsive
  cards with annotated images when available, camera and RAW badges, UTC
  timestamp, filename, and detection count; cursor `next_cursor` Load more
  pagination with Back to newest (no numbered total pages); filters, sort, and
  cursor state preserved in the hash URL; loading skeleton, empty, error/retry,
  and image-unavailable states;
- frame detail with a 68/32 split, annotated/raw toggle (Raw disabled with a
  note when no raw sibling exists), metadata, compact detections table (label
  with class dot/class ID, score, pixel box, normalized box), client-side SVG
  box overlay for the Raw view using `normalized_box` with class colors and
  label+score chips (annotated JPEGs already have pipeline-drawn boxes),
  and Previous/Next plus `[`/`]` keyboard navigation. Detail hashes carry the
  filter/sort context, and direct `#/frames/{id}` deep links reconstruct
  position and adjacent frames through `/frames/{id}/neighbors` (showing an
  explicit not-in-result state when filters exclude the frame);
- a latest saved-frame view explicitly labeled as the newest saved detection
  frame, **not live video**, with segmented off/2/5/10 second auto-refresh
  polling `/frames?limit=1` (optional camera/label filters), manual refresh,
  pause while the tab is hidden, no overlapping requests, and last-good-frame
  retention with status/error on transient failures. When the newest frame id
  changes it fetches `GET /frames/{id}` detail for detected objects and the
  inspector detections and annotations already drawn in the JPEG, with an Open
  in Frame Detail action;
- a read-only Configuration view (`#/config`) that fetches `GET /config` and
  displays every effective section option (including derived defaults and unset
  optional overrides) plus the camera table. Changing options requires editing
  the TOML file and restarting Pharus.

Only `/ui`, `/ui/`, `/ui/index.html`, `/ui/assets/app.js`,
`/ui/assets/app.css`, and `/ui/favicon.svg` are served; unknown/traversal
assets return JSON `404`. UI routes are GET-only, reject query parameters, use
the existing bounded workers/timeouts/shutdown checks, and never read the
filesystem or SQLite. With `serve_ui = false` (default), `/ui` and all asset
routes return `404` without filesystem or index access. UI responses include
the same-origin CSP `default-src 'self'; img-src 'self'; script-src 'self';
style-src 'self'`, `X-Content-Type-Options: nosniff`, and `Cache-Control:
no-cache`. There are no external CDN, font, or image requests; all index values
are rendered as escaped text. Images/raw still depend on `api.serve_images =
true` and the path-safe image routes; missing/pruned images or disabled image
serving show an explicit placeholder, and sidecars/arbitrary files are never
served.

Limits: the UI has no live video, WebRTC, HLS, or streaming endpoints; latest
refresh polls saved index frames. It has no built-in TLS or authentication, no
CORS, no keep-alive/compression, no generated thumbnails, no numbered total
pages, and no server-side persisted UI state. Image/raw routes support single
byte-range requests, and detail deep links reconstruct filtered result-set
context. Keep the loopback default or place it behind a trusted authenticated
TLS reverse proxy as documented in [`docs/deployment.md`](deployment.md).
Native GStreamer WebRTC live viewing is a deferred roadmap F6 direction
(preferred over external restreamers such as go2rtc), not part of E4. Rebuild
the committed bundle with `npm --prefix web ci && npm --prefix web run build`
after changing `web/`. See [ADR 0014](adr/0014-web-ui.md) and
[ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md).

## 8. Verification

Run these sequentially. Do not run the Pharus Coral tests and the NNStreamer
Coral tests at the same time; concurrent USB access can abort the device
session.

```bash
npm --prefix web ci
npm --prefix web run build
npm --prefix web test
cargo fmt --check
cargo clippy --all-targets
cargo test
meson test -C /path/to/nnstreamer/build \
  unittest_edgetpu unittest_filter_shared_model unittest_filter_common
```

The Pharus tests skip cleanly when the CPU model, the videos, the RTSP helper,
the `inter` plugin, the NNStreamer GStreamer elements, or the Coral is missing.
Motion-gating unit tests cover diff decisions/config, render tests cover
pipeline placement and disabled byte-for-byte behavior, and CPU integration
tests cover static-vs-moving synthetic clips, display/raw liveness, stats, and
events; they use the same CPU-model/NNStreamer skip guards. Object-tracking
unit tests cover matching, IoU thresholds, duplicates/crossing, lifecycle and
timeout, capacity, gaps, and resets; a synthetic tensor-fed collector test
covers ordered lifecycle events without model/video/NNStreamer assets, and CPU
supervisor tests cover disabled tracking, ordered events/stats, loop seeks,
and a motion-gated static clip with the same skip guards.
The NNStreamer USB tests skip cleanly when no Coral is present. Statistics,
events, metrics, SQLite index, HTTP query API, and embedded web UI integration
tests use the same CPU model and NNStreamer skip guards; unit tests for config,
events, Prometheus formatting, SQLite storage/queue/read-only queries, embedded
UI assets, API routing/query/worker behavior, and frontend Vitest tests run
without NNStreamer or hardware. Rebuild `web/dist` with the npm commands above
when changing `web/` source; normal `cargo build` and `cargo test` use the
committed bundle.
The GitHub Actions workflow runs `cargo fmt --check`, clippy, the RTSP helper
build, and `cargo test` on Ubuntu 24.04. It installs NNStreamer and its
TensorFlow Lite subplugin from `ppa:nnstreamer/ppa`, checks the required tensor
elements, and downloads the public CPU model plus small synthetic MP4 clips
with `scripts/prepare-test-assets`, then caches the assets. CI sets
`PHARUS_TEST_REQUIRE_ALL=1` so missing NNStreamer elements, CPU model, videos,
the `inter` plugin, or the RTSP test server fail instead of skipping. CPU
inference and RTSP tests, including the daemon RTSP reconnect test, run in CI;
only the Coral/EdgeTPU and YOLOv5 model tests are exempt, and the Coral tests
stay disabled because the runner has no device.

## 9. Troubleshooting

- **The Coral is not found.** Run `scripts/coral-usbip --status` (WSL) or check
  `lsusb`. Confirm the user is in `plugdev` and the udev rule is installed.
  After a firmware upload, the USB ID changes; `scripts/coral-usbip --reset`
  re-attaches it.
- **`tensor_filter` is missing.** NNStreamer is not installed or not visible to
  GStreamer. Check `gst-inspect-1.0 tensor_filter` and the build's
  `GST_PLUGIN_PATH`.
- **The model cannot be opened.** The CPU backend cannot run an
  `*_edgetpu.tflite` model. Use the plain model for `backend = "cpu"`.
- **The CPU backend is not found.** Build NNStreamer with
  `libtensorflow-lite-dev` and make sure the `tensorflow-lite` subplugin is in
  the installed plugin set.
- **Display problems.** Use `ximagesink` on WSLg. Tiled mode needs the `inter`
  plugin from `gstreamer1.0-plugins-bad`; without it Pharus falls back to
  per-camera windows. Set `display_mode = "windows"` to force that fallback.
- **Disk fills up.** Set `output.max_files_per_camera` and/or
  `output.retention_days`; both default to unlimited. Keep `detect_fps` low;
  see the warning in the [README](../README.md#warning-disk-use).
- **Metadata sidecars are missing or startup rejects the mode.** Set
  `output.metadata = true` and use one of the supported detector decoder modes
  (`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, `yolov10`). Sidecars use
  the same stem as the JPEG and are written after the sink completion message;
  see [ADR 0006](adr/0006-structured-detection-metadata.md).
- **Label filters save nothing or startup rejects a label.** Check that every
  `output.label_filter` entry matches a line in the label file exactly, and use
  one of the supported detector decoder modes. Filtering is frame-level and
  uses the same decoded detections as metadata; see
  [ADR 0007](adr/0007-label-filters.md).
- **Raw frames are missing or doubled in disk use.** Check `output.raw_frames`;
  raw copies are named `<stem>_raw.jpg` next to the annotated JPEG and are
  staged/renamed as a pair. Caps count annotated/raw pairs as one logical frame,
  so a cap of N can leave up to 2N JPEGs plus sidecars. See
  [ADR 0008](adr/0008-raw-frames.md).
- **Motion gating saves nothing on a moving scene or fails startup.** Check
  `[motion] enabled` and the validation bounds (`analysis_width`/`height`
  8..=320, `pixel_threshold` 1..=255, `min_changed_ratio` 0..=1,
  `hold_seconds` 0..=300, `evaluation_interval_ms` 0..=60000). The first frame
  is always a skipped baseline; lower `pixel_threshold`/`min_changed_ratio` or
  raise `analysis_width`/`analysis_height` for small or low-contrast motion,
  and use `hold_seconds` for slow motion. `motion_triggered=0` with
  `latency_ms=n/a` means the detector was skipped; startup failure mentioning
  the built-in motion gating element means registration failed. See
  [ADR 0016](adr/0016-motion-gating.md).
- **Tracking emits no events or startup rejects the decoder.** Check
  `[tracking] enabled = true`, the validation bounds (`iou_threshold` in
  `(0, 1]`, `max_age` 0..=1000, `min_hits` 1..=1000, `max_tracks` 1..=1024),
  and that the detector uses a Rust-supported decoder mode. Lower
  `iou_threshold` for fast motion or reduce `min_hits` if frames are
  sparse; `tracking_dropped > 0` means unmatched detections exceeded
  `max_tracks`. Tracks can stay active through motion-gated idle periods by
  design because aging counts detection frames. Track IDs and history are not
  persisted across daemon restarts. See [ADR 0017](adr/0017-object-tracking.md).
- **No statistics logs appear.** Check `[supervision]
  stats_interval_seconds`; 0 disables them, and the default 60 seconds still
  logs a final line when a short run stops. Stats are written to stderr with the
  other `pharus[camera]` lifecycle lines. `detections=n/a` means the selected
  detector decoder mode has no Rust decoder; supported modes are listed in
  [ADR 0009](adr/0009-camera-statistics.md).
- **Statistics show unexpected latency or drop counts.** `latency_ms` is the
  native `tensor_filter` average over the recent 10 inferences, not end-to-end
  latency. `dropped` counts rate-limiter and cooldown drops plus label-filter
  rejections; score-gated frames are not counted because `tensor_if` has no
  counter. See [ADR 0009](adr/0009-camera-statistics.md).
- **The metrics endpoint refuses to start or is unreachable.** Metrics are off
  unless `[metrics] enabled = true`. The default bind is loopback
  `127.0.0.1:9100`; another process using the address causes a clear startup
  error. Check `metrics.bind` is `IP:PORT` (IPv6 in brackets). See
  [ADR 0010](adr/0010-events-and-metrics.md).
- **Metrics lag or event drops increase.** Events are best-effort under
  backpressure. A slow consumer can fill `metrics.event_queue_capacity` (default
  256) and increments `pharus_events_dropped_total`; periodic cumulative stats
  snapshots correct per-camera totals. Plain counter mode updates saved counts
  at the metrics sampling interval (~1 s). Counters reset when the daemon
  process restarts. See [ADR 0010](adr/0010-events-and-metrics.md).
- **The SQLite index fails to start or has gaps.** The index is off unless
  `[index] enabled = true`; an unusable path, a directory path, a corrupt
  database, or an unsupported schema version fails startup with the path in the
  error. The detector decoder mode must be supported. Index rows cover frames
  saved while indexing was enabled (older sidecars are not backfilled), and
  queue backpressure can drop index events rather than blocking cameras. See
  [ADR 0011](adr/0011-sqlite-index.md).
- **The HTTP query API refuses to start, returns errors, or is unreachable.**
  The API is off unless `[api] enabled = true`, and enabling it also requires
  `[index] enabled = true`. The default bind is loopback `127.0.0.1:8080`;
  occupied addresses and unusable index paths fail startup with clear errors.
  Check `api.bind` is `IP:PORT` (IPv6 in brackets) and that limits/timeouts are
  in range. `400` responses include a JSON error code/message for malformed
  requests, unknown/duplicate query parameters, or invalid limit/offset/id;
  `limit` above `api.max_limit` is rejected rather than clamped, and cursor
  plus offset together or malformed/oversized cursors return `invalid_query`.
  Image routes return `404` unless `api.serve_images = true`; when enabled,
  missing/pruned/unsafe/symlinked/sidecar paths return JSON `404`, and a
  missing/non-directory `output.root` fails startup. Image ranges return
  `206`/`416`, and sorted/total queries use `sort`/`include_total`. There is no
  built-in TLS/auth and no mutation endpoint; keep it on loopback or behind a
  trusted TLS/auth proxy ([`docs/deployment.md`](deployment.md)). See
  [ADR 0012](adr/0012-http-query-api.md),
  [ADR 0013](adr/0013-api-images-metrics-cursors.md), and
  [ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md).
- **The web UI at `/ui` returns 404 or shows unavailable images.** The UI is
  off unless `api.serve_ui = true` and requires `api.enabled = true` with
  `index.enabled = true`. Images and the annotated/raw toggle require
  `api.serve_images = true`; stale/pruned files or missing raw siblings show
  the image-unavailable placeholder. There is no live video, WebRTC, HLS, or
  streaming, no external CDN/fonts/assets, and no built-in TLS/auth; keep
  loopback or a trusted authenticated TLS proxy
  ([`docs/deployment.md`](deployment.md)). If `web/` source changed, rebuild
  the committed `web/dist` with `npm --prefix web ci && npm --prefix web run
  build`. See [ADR 0014](adr/0014-web-ui.md) and
  [ADR 0015](adr/0015-api-ui-follow-ups-and-proxy-boundary.md).
