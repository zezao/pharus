# ADR 0006: Structured Detection Metadata

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0007](0007-label-filters.md)
  - [ADR 0008](0008-raw-frames.md)

## Context

The native pipeline draws boxes into each saved JPEG, but it does not expose
the detections as data. Roadmap C1 asks for a Rust-side decoder of the
detector's tensors, and B1 asks for structured metadata next to each saved
frame: labels/classes, scores, boxes, and a UTC time.

The pipeline already has everything needed before the overlay and gate: the
`det.` tee carries the detector's output tensors, after any dequantization
`tensor_transform`. What is missing is a way to read those tensors, match them
to the JPEG that `multifilesink` actually wrote, and write a sidecar without
moving frames or JPEG bytes through Rust.

## Decision

### Configuration

Add `output.metadata`, a boolean that defaults to `false`. The default keeps
the existing pipeline, names, files, cooldowns, caps, and retention unchanged.
Setting `output.metadata = true` writes one JSON sidecar next to every saved
JPEG in both counter and timestamp naming modes. Optional `output.label_filter`
reuses this decoder on the same `appsink` branch to decide which staged frames
are saved ([ADR 0007](0007-label-filters.md)). The one-pipeline-per-camera
topology and the shared detector key do not change.

### Native pipeline branch

When metadata or label filtering is enabled, the camera pipeline gains one
optional branch from `det.` (only once even if both are enabled):

```text
det. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0
     ! appsink name=metadata_sink sync=false async=false emit-signals=false
               max-buffers=16 leaky-type=downstream
```

The rest of the pipeline is unchanged. `multifilesink` also gets
`post-messages=true` in counter mode; timestamp mode already uses it to rename
staging files. The supervisor already owns each camera's bus and now handles
the completion message in both modes when metadata is enabled.

The appsink has no signal callbacks and touches no disk. The camera supervisor
pulls samples from it between bus messages. All file writes happen in that
supervisor thread, never in a GStreamer streaming callback. Label filtering
uses the same decoded detections to keep or remove staged pending frames; only
kept frames are renamed to final counter/timestamp names and get sidecars.
Per-camera statistics also reuse this branch to count decoded frames and
detections when enabled; sidecars are still written only when
`output.metadata = true` ([ADR 0009](0009-camera-statistics.md)).

### Rust tensor handling (C1/B1)

GStreamer still decodes video, draws boxes, gates frames, encodes JPEGs, and
writes files. Rust only reads the small detector-output tensors:

- A sample's `other/tensor` caps contain one memory block. `other/tensors,
  format=static` contains one memory block per tensor, with the element type
  listed in the `types` caps field.
- `format=flexible` uses NNStreamer's 128-byte `GstTensorMetaInfo` header in
  front of each tensor payload. The header carries magic `0xfeedcced`, the
  NNStreamer tensor-type code, and dimensions; the payload starts at byte 128.
- The decoder maps each `GstMemory` read-only with `gstreamer-rs`, copies the
  scalar values into a small `Vec<f32>`, and releases the map immediately. It
  never maps a video frame or JPEG. Values are read in native byte order, the
  same order NNStreamer writes them.
- The supported detector decoder modes are `mobilenet-ssd-postprocess`
  (four float tensors: locations, classes, scores, count; the order and
  threshold come from `decoder_option3`), `yolov5`/`yolov8` (one float tensor
  decoded with class/objectness scoring, scaling, threshold, and NMS matching
  the native `bounding_boxes` decoder), and `yolov10`. Enabling metadata with
  another mode fails at startup instead of writing empty or misleading data.
- Labels come from the configured label file. Boxes are produced in saved-frame
  pixels using the same scaling/rounding path as the native decoder and draw
  code, and also include normalized `xmin/ymin/xmax/ymax` values. Scores are
  filtered by the same threshold that decides which boxes are drawn.

### Pairing detections with saved JPEGs

Every detection buffer keeps its GStreamer PTS. The supervisor decodes samples
into a bounded queue (256 frames), keyed by PTS. A `GstMultiFileSink` completion
message gives the saved buffer's PTS in its `timestamp` field. When the message
is handled, the supervisor drains pending appsink samples and looks for the
exact PTS, falling back to the nearest queued detection for that pipeline. The
matched entry and older skipped entries are discarded, and the queue is cleared
when a looping file seeks back to the start. If the first completion message
races the appsink branch, the supervisor waits briefly for the matching tensor
rather than writing an empty sidecar. All of this happens in the camera's own
thread; no cross-camera state exists.

### Sidecar schema and names

The sidecar path replaces `.jpg` with `.json`, so both naming modes keep their
existing JPEG names. A collision suffix belongs to the JPEG stem and therefore
to the sidecar too. When `output.raw_frames = true`, the raw sibling
`<stem>_raw.jpg` gets its own `<stem>_raw.json` sidecar with the same schema,
completion timestamp, and detections ([ADR 0008](0008-raw-frames.md)):

```text
frame00000001.jpg          + frame00000001.json
frame_20261213T161845.123456789Z.jpg
                           + frame_20261213T161845.123456789Z.json
frame_20261213T161845.123456789Z_1.jpg
                           + frame_20261213T161845.123456789Z_1.json
frame00000001_raw.jpg      + frame00000001_raw.json        (raw_frames = true)
```

The JSON document is pretty-printed UTF-8 with a trailing newline:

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

The timestamp is UTC with nanosecond precision. In timestamp naming mode it is
the same instant encoded in the JPEG filename (the file-completion time when
the supervisor handled the `multifilesink` message). In counter mode it is the
same file-completion time recorded when the message is handled. Like timestamp
names, it lags camera exposure by pipeline latency and is not a substitute for
sensor timestamps.

### Restarts, collisions, and retention

- Sidecars are created with `create_new` and are never overwritten. Counter
  start-index scanning treats an existing `frameNNNNNNNN.json` as occupying its
  number, so an orphaned sidecar cannot be overwritten after a restart.
- Timestamp renaming treats an existing companion `.json` as a collision and
  advances the `_1`, `_2`, ... suffix before moving the JPEG. The sidecar is
  written after the rename with the final stem.
- Pruning removes the matching `.json` sidecar when it deletes a managed JPEG
  in either naming style; with raw frames it also removes the raw JPEG and its
  sidecar with the annotated pair. Caps and retention still count and order
  logical frames (annotated/raw pairs count once), not sidecars. Pending files,
  orphan sidecars, and unrelated `.json` files are never touched.
  Label-filtered frames are only given final names and sidecars after the
  filter accepts them; rejected pending files are removed without sidecars.
- Mode transitions use the same per-camera directory and the same rules as
  JPEGs: timestamp names are ignored by the counter scan, and counter names and
  sidecars do not collide with timestamp names.

## Consequences

Positive:

- Users can opt into structured labels, scores, boxes, and UTC time without
  changing the native JPEG path, naming, cooldown, caps, or retention.
- Decoding is plain Rust with unit tests for tensors, labels, thresholds,
  scaling, NMS, PTS matching, JSON output, collisions, and pruning.
- No custom GStreamer/NNStreamer plugin and no routing between cameras.
- Rust still never touches video frames or JPEG bytes.

Negative:

- Optional metadata depends on NNStreamer caps/tensor layout and on matching
  each supported native decoder's postprocessing rules. A new decoder mode
  needs a Rust decoder addition before `output.metadata = true` accepts it.
- Each detection frame copies a few kilobytes of tensor scalars into Rust.
- The metadata timestamp is file-completion time, not exposure time, and there
  are no tracking IDs or event lifecycle fields.
- The first saved frame can briefly wait in the supervisor if its detection
  sample has not reached the appsink yet.

## Alternatives Considered

### A JSON `tensor_decoder` subplugin

This would keep all decoding native, but no JSON decoder exists in the stock
NNStreamer tree, and writing one adds a C/C++ plugin plus a new build artifact
for a small, model-specific output. The `appsink` branch is less code and is
unit-testable in Rust.

### Move JPEG writing into Rust with metadata

Reading JPEG buffers through an appsink and writing both files in Rust would
make the sidecar atomic with the frame, but it moves media bytes through Rust
and duplicates the proven `multifilesink` path. ADR 0005's message-and-rename
handler already gives collision-safe completion events, so only the small
tensor branch uses Rust.

### Embedding metadata in JPEG EXIF/XMP

That keeps one file, but it adds an encoder dependency and still needs a JPEG
parser for consumers. A separate `.json` file is directly inspectable and
matches roadmap B1.

### Always writing sidecars by default

Rejected to preserve existing output behavior. The feature is opt-in with
`output.metadata = true`, and the default rendered pipeline is unchanged.

## Follow-up

- Done: `output.metadata = true` renders the appsink branch and completion
  messages for both naming modes; decoding, sidecar writing, restart/collision
  handling, and pruning are covered by unit and CPU integration tests.
- Extend `src/metadata.rs` when a new `detector.decoder_mode` is added, and add
  a synthetic tensor test for it.
- Done: optional label filters reuse this decoder/appsink path with staging and
  collision-safe finalization ([ADR 0007](0007-label-filters.md)).
- Done: per-camera statistics reuse the detector appsink decoder for detection
  counts without writing sidecars when metadata is off
  ([ADR 0009](0009-camera-statistics.md)).
- Structured events and Prometheus metrics are implemented separately from
  the metadata decoder ([ADR 0010](0010-events-and-metrics.md)); the optional
  SQLite index reuses the same decoded detections and event stream without
  requiring sidecars ([ADR 0011](0011-sqlite-index.md)). Tracking remains
  roadmap work (`C3`).
