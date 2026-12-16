# Configuration Reference

Pharus reads a TOML file at startup:

```bash
cargo run --release -- config/pharus.toml
```

If no path is given, it reads `config/pharus.toml`. `--display` forces
`output.display = true`. The same file can be shared with `pharus-rtsp-server`;
that tool reads `[rtsp_server]` and camera `video` paths, while the daemon
ignores them.

Configuration is validated before listeners or cameras start. Invalid values,
missing required fields, duplicate camera IDs, unreadable model/label files,
or invalid combinations fail startup with a message naming the field. Relative
paths are resolved from the process working directory, not from the TOML
file's directory. Keys not listed below are ignored.

The complete example configurations live in [`config/`](../config/).

## Top-level structure

| Table | Required | Purpose |
|---|---|---|
| `[detector]` | yes | Detector backend, model, labels, threshold, and model overrides |
| `[output]` | yes | Saved JPEG output, display, sidecars, raw frames, and disk limits |
| `[[cameras]]` | yes, at least one | One entry per camera or video source |
| `[motion]` | no | Optional motion gating before inference |
| `[tracking]` | no | Optional per-camera object tracking |
| `[supervision]` | no | Stall timeout and periodic statistics logging |
| `[pipeline]` | no | GStreamer pipeline timing |
| `[metrics]` | no | Optional Prometheus-style metrics endpoint |
| `[index]` | no | Optional SQLite saved-frame index |
| `[api]` | no | Optional read-only HTTP API and embedded web UI |
| `[rtsp_server]` | no | Only used by `pharus-rtsp-server` |

## `[detector]`

| Option | Type | Default | Description |
|---|---|---|---|
| `backend` | string | required | `"edgetpu"` for Coral or `"cpu"` for TensorFlow Lite. The CPU backend needs a plain TFLite model, not an `*_edgetpu.tflite` model. |
| `device` | string | `"usb"` for EdgeTPU | `"usb"` or `"pci"`. Only valid with `backend = "edgetpu"`; setting it with `"cpu"` is rejected. |
| `model` | path | required | TFLite model file. Must exist and be readable. |
| `labels` | path | required | Label file, one label per line. Must exist and be readable. |
| `score_threshold` | float | required | Detection threshold in `(0, 1]`. Also feeds the decoder's native score gate/option string. |
| `shared_key` | string | `"pharus-detector"` | Non-empty key for sharing one EdgeTPU model instance across camera pipelines. |
| `input_width` | integer | derived from model | Model input width, positive. Set both input dimensions to override the model file. |
| `input_height` | integer | derived from model | Model input height, positive. |
| `decoder_mode` | string | inferred when possible | NNStreamer decoder mode, for example `"mobilenet-ssd-postprocess"`, `"yolov5"`, `"yolov8"`, `"yolov10"`, or `"yolov8-obb"`. Metadata sidecars, label filters, SQLite indexing, and tracking require `"mobilenet-ssd-postprocess"`, `"yolov5"`, `"yolov8"`, or `"yolov10"`. |
| `output_order` | string | inferred for SSD | Four colon-separated output tensor indexes forming a permutation of `0,1,2,3`, for example `"0:1:2:3"` or `"3:2:1:0"`. |
| `output_type` | string | derived from model | Tensor element type override: `float32`/`float`, `float16`, `int8`, `uint8`, `int16`, `int32`, `int64`, `bool`, or `string`. |
| `output_scale` | float | derived from model | Positive finite quantization scale for dequantizing quantized outputs. |
| `output_zero_point` | integer | derived from model (or `0`) | Quantization zero point for dequantizing quantized outputs. |
| `decoder_option3` | string | generated | Raw decoder `option3` override. Generated automatically from mode/order/threshold for `mobilenet-ssd-postprocess`, `yolov5`, and `yolov8`; set explicitly for other modes or custom decoder tuning. |
| `gate_score_tensor` | integer | `output_order[2]` | Output tensor index used by the native score gate. Required when `gate` is enabled and no `output_order` is available. |
| `gate` | bool | `true` for `mobilenet-ssd-postprocess`, else `false` | Drop frames below the score threshold in the native pipeline. Non-gated models such as YOLO filter empty/invalid frames in the Rust detection path when that path is active. |

Overrides are only needed when the model cannot be inspected or a value must be
forced. If all of `input_width`, `input_height`, `decoder_mode`, and
`output_type` are set, Pharus can fall back to explicit detector settings when
the TFLite file cannot be parsed.

## `[output]`

| Option | Type | Default | Description |
|---|---|---|---|
| `root` | path | required | Output root directory, non-empty. Created at startup. Frames go to `<root>/<camera-id>/`. |
| `jpeg_quality` | integer | required | JPEG quality in `1..=100`. |
| `naming` | string | `"counter"` | `"counter"` writes `frame%08d.jpg`; `"timestamp"` writes UTC names such as `frame_20261213T161845.123456789Z.jpg`. |
| `display` | bool | `false` | Open a live display window for local testing. `--display` overrides this to true. |
| `display_mode` | string | `"tiled"` | `"tiled"` puts all cameras in one grid window; `"windows"` opens one sink window per camera. |
| `display_sink` | string | `"autovideosink"` | GStreamer video sink factory (for example `"ximagesink"` or `"waylandsink"`). When `display = true` it must be non-empty and contain only ASCII letters, digits, `_`, or `-`. |
| `display_columns` | integer | near-square grid | Optional positive tiled-display column count. Clamped to the number of cameras. |
| `max_files_per_camera` | integer | unlimited | Optional positive per-camera frame cap. Oldest frames are deleted first; annotated/raw pairs count as one frame. |
| `retention_days` | integer | unlimited | Optional positive age limit. Frames older than this are deleted at startup and periodically. |
| `cooldown_seconds` | integer | off | Optional positive minimum interval between saved frames. |
| `metadata` | bool | `false` | Write a JSON sidecar next to each saved JPEG with camera, timestamp, dimensions, and decoded detections. Requires a Rust-supported decoder mode. |
| `label_filter` | array of strings | `[]` | Optional list of non-empty labels. A frame is saved only if a decoded detection matches one of them. Every label must exist in the detector label file, and the decoder mode must be Rust-supported. |
| `raw_frames` | bool | `false` | Also save an unannotated sibling `<stem>_raw.jpg` for each kept frame. Requires pairing with the annotated frame; caps and retention count pairs as one frame. |

## `[motion]`

| Option | Type | Default | Range | Description |
|---|---|---|---|---|
| `enabled` | bool | `false` | | Enable the built-in `motiongate` element before detector inference. |
| `analysis_width` | integer | `64` | `8..=320` | Downscaled luma analysis width. |
| `analysis_height` | integer | `48` | `8..=320` | Downscaled luma analysis height. |
| `pixel_threshold` | integer | `25` | `1..=255` | Minimum absolute luma delta for a pixel to count as changed. |
| `min_changed_ratio` | float | `0.02` | `0.0..=1.0` | Fraction of changed pixels required to trigger inference. Must be finite. |
| `hold_seconds` | float | `2.0` | `0..=300` | Keep inference active for this long after the last motion. Must be finite. |
| `evaluation_interval_ms` | integer | `0` | `0..=60000` | Minimum PTS interval between motion diffs; `0` evaluates every detection-rate frame. |

Motion gating is global to the daemon. Skipped frames produce no detections,
saved frames, sidecars, index rows, or tracking updates. The first frame,
caps/dimension changes, and seeks reset the baseline and are skipped.

## `[tracking]`

| Option | Type | Default | Range | Description |
|---|---|---|---|---|
| `enabled` | bool | `false` | | Enable deterministic per-camera IoU object tracking. Requires a Rust-supported decoder mode. |
| `iou_threshold` | float | `0.3` | `(0, 1]` | Minimum normalized-box IoU for a track/detection match. Must be finite. |
| `max_age` | integer | `5` | `0..=1000` | Consecutive missed detection frames tolerated before a track ends. |
| `min_hits` | integer | `2` | `1..=1000` | Matched detection frames required to confirm a track. |
| `max_tracks` | integer | `64` | `1..=1024` | Maximum active tracks per camera; extra unmatched detections count as dropped. |

Tracking is global to the daemon. Track IDs stay monotonic across pipeline
restarts within a supervisor but reset on daemon restart.

## `[supervision]`

| Option | Type | Default | Description |
|---|---|---|---|
| `stall_timeout_seconds` | integer | `15` | Supervisor stall timeout in seconds. |
| `stats_interval_seconds` | integer | `60` | Periodic per-camera stats log interval in seconds; `0` disables periodic and final stats logging. |

## `[pipeline]`

| Option | Type | Default | Description |
|---|---|---|---|
| `compositor_latency_ms` | integer | `100` | Compositor latency used to pair saved video and detection overlay frames. |

## `[metrics]`

| Option | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `false` | Serve Prometheus text format at `GET /metrics`; no socket is bound when false. |
| `bind` | string | `"127.0.0.1:9100"` | `IP:PORT` socket address (`localhost` is not accepted; IPv6 uses brackets such as `[::1]:9100`). |
| `event_queue_capacity` | integer | `256` | Positive capacity of the bounded daemon event channel. Full queues drop events instead of blocking cameras. |

## `[index]`

| Option | Type | Default | Description |
|---|---|---|---|
| `enabled` | bool | `false` | Record saved frames and decoded detections in SQLite. Requires a Rust-supported decoder mode. |
| `path` | path | `"pharus-index.sqlite3"` | SQLite database file path. Must be non-empty and not a directory when enabled. Parent directories are created. |

## `[api]`

| Option | Type | Default | Range / requirement | Description |
|---|---|---|---|---|
| `enabled` | bool | `false` | Requires `index.enabled = true` | Start the read-only HTTP query API. |
| `bind` | string | `"127.0.0.1:8080"` | `IP:PORT` socket address | API listener address. Loopback by default; there is no built-in TLS or auth. |
| `max_connections` | integer | `16` | `1..=256` | Maximum concurrent API connections/workers. |
| `request_timeout_ms` | integer | `2000` | `1..=60000` | Request/response timeout in milliseconds. |
| `default_limit` | integer | `50` | `1..=max_limit` | Default `GET /frames` page size. |
| `max_limit` | integer | `200` | `1..=1000` | Maximum `GET /frames` page size. |
| `serve_images` | bool | `false` | requires usable `output.root` | Serve indexed annotated/raw JPEGs at `/frames/{id}/image` and `/frames/{id}/raw`, including single byte ranges. |
| `serve_ui` | bool | `false` | requires `api.enabled = true` and `index.enabled = true` | Serve the embedded read-only web UI under `/ui`. |

The API also exposes `GET /config`, which returns the effective daemon
configuration as JSON for the UI's read-only Configuration page. It includes
configured paths and camera URIs, so keep the API on loopback or behind a
trusted authenticated reverse proxy as described in
[`deployment.md`](deployment.md).

## `[[cameras]]`

Each `[[cameras]]` entry defines one pipeline and supervisor thread. At least
one is required; IDs must be unique and match `[A-Za-z0-9_-]+` because the ID is
also the output subdirectory name.

| Option | Type | Default | Description |
|---|---|---|---|
| `id` | string | required | Unique camera ID matching `[A-Za-z0-9_-]+`. |
| `uri` | string | required | Non-empty source URI, for example `rtsp://...` or `file:///absolute/path/clip.mp4`. |
| `detect_fps` | integer | required | Positive detection rate per second. The display/raw path still runs at the source rate. |
| `width` | integer | required | Positive saved-frame width. |
| `height` | integer | required | Positive saved-frame height. |
| `loop` | bool | `false` | Rewind `file://` sources on end of stream. Only allowed when `uri` starts with `file://`. |
| `video` | path | none | Only used by `pharus-rtsp-server`: local video file to serve for this camera. The daemon ignores it. `source` is accepted as an alias by the RTSP server. |

## `[rtsp_server]` (RTSP demo server only)

These options are read by `pharus-rtsp-server` and ignored by the daemon.

| Option | Type | Default | Description |
|---|---|---|---|
| `host` | string | `"127.0.0.1"` | Host used in generated RTSP URIs and for stream probing. |
| `base_port` | integer | `8554` | Starting RTSP port for `file://` cameras (incremented per camera). |
| `loop` | bool | `true` | Rewind each served video when it reaches end of stream. |

`pharus-rtsp-server` maps `rtsp://` cameras with a `video` file to that exact
URI and serves `file://` cameras from `base_port` with mount `/<camera-id>`.
`--write-config PATH` writes a copy of the TOML with rewritten camera URIs.

## Complete annotated example

```toml
[detector]
backend = "edgetpu"            # "edgetpu" | "cpu"
device = "usb"                 # "usb" | "pci"; edgetpu only
model = "models/yolov5s-int8-96_edgetpu.tflite"
labels = "models/coco_labels.txt"
score_threshold = 0.25
shared_key = "pharus-demo"
# Optional model overrides; normally derived from the TFLite file:
# input_width = 96
# input_height = 96
# decoder_mode = "yolov5"
# output_order = "0:1:2:3"
# output_type = "uint8"
# output_scale = 0.009883733
# output_zero_point = 3
# decoder_option3 = "0:0.25:0.45"
# gate_score_tensor = 2
# gate = false

[output]
root = "/tmp/pharus-demo/detections"
jpeg_quality = 85
naming = "counter"             # "counter" | "timestamp"
display = true
display_mode = "tiled"         # "tiled" | "windows"
display_sink = "ximagesink"
# display_columns = 2
# max_files_per_camera = 5000
# retention_days = 7
# cooldown_seconds = 2
metadata = true
label_filter = ["person", "car"]
raw_frames = true

[motion]
enabled = false
analysis_width = 64
analysis_height = 48
pixel_threshold = 25
min_changed_ratio = 0.02
hold_seconds = 2.0
evaluation_interval_ms = 0

[tracking]
enabled = true
iou_threshold = 0.3
max_age = 5
min_hits = 2
max_tracks = 64

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[pipeline]
compositor_latency_ms = 100

[metrics]
enabled = false
bind = "127.0.0.1:9100"
event_queue_capacity = 256

[index]
enabled = true
path = "/tmp/pharus-demo/pharus-index.sqlite3"

[api]
enabled = true
bind = "127.0.0.1:8080"
max_connections = 16
request_timeout_ms = 2000
default_limit = 50
max_limit = 200
serve_images = true
serve_ui = true

[[cameras]]
id = "crowded"
uri = "rtsp://127.0.0.1:8554/crowded"
video = "/path/to/videos/crowded_city.mp4"  # pharus-rtsp-server only
detect_fps = 2
width = 640
height = 360

[[cameras]]
id = "pedestrians"
uri = "rtsp://127.0.0.1:8555/pedestrians"
video = "/path/to/videos/pedestrians.mp4"  # pharus-rtsp-server only
detect_fps = 2
width = 640
height = 360

# Optional RTSP demo server settings (ignored by the daemon):
# [rtsp_server]
# host = "127.0.0.1"
# base_port = 8554
# loop = true
```

## Related documentation

- [Setup guide](setup.md)
- [RFC 0001: Phase 1 detection frames](rfc/0001-phase1-detection-frames.md)
- [ADR 0004: Detector backends](adr/0004-detector-backends-and-hardware.md)
- [ADR 0005: Saved-frame output](adr/0005-saved-frame-output.md)
- [ADR 0010: Events and metrics](adr/0010-events-and-metrics.md)
- [ADR 0011: SQLite index](adr/0011-sqlite-index.md)
- [ADR 0012: HTTP query API](adr/0012-http-query-api.md)
- [ADR 0014: Web UI](adr/0014-web-ui.md)
- [ADR 0016: Motion gating](adr/0016-motion-gating.md)
- [ADR 0017: Object tracking](adr/0017-object-tracking.md)
- [Deployment behind a trusted reverse proxy](deployment.md)
