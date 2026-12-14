# ADR 0007: Label Filters

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0006](0006-structured-detection-metadata.md)

## Context

Roadmap item A4 asks for label filters, for example saving only frames that
contain a `person` or a `car`. The native pipeline already draws boxes, gates on
the top score, encodes, and writes the JPEG. NNStreamer's `tensor_if` can
compare a fixed scalar value, but it cannot search the decoded detection list
for any allowed class.

[C1/B1](0006-structured-detection-metadata.md) added an `appsink` branch on the
detector output and a Rust decoder that turns the model's tensors into labels,
scores, and boxes. Label filters can reuse that decoded representation without
moving video frames or JPEG bytes into Rust. The question is where to apply the
filter so that existing naming, cooldown, disk caps, retention, metadata, and
restart safety all keep working.

## Decision

### Configuration and validation

Add `output.label_filter`, a list of label names. It defaults to an empty list,
which keeps the existing pipeline, naming, files, cooldowns, caps, retention,
and metadata behavior unchanged.

```toml
[output]
label_filter = ["person", "car"]
```

- Every entry must be a non-empty string.
- Every entry must exist in the detector's label file. Unknown labels fail at
  startup with a clear message instead of silently dropping every frame.
- The detector decoder mode must be one of the modes the Rust detector decoder
  supports: `mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, or `yolov10`. The
  same modes are required by `output.metadata`.
- The filter applies to every camera, and the one-pipeline-per-camera topology
  and shared detector are unchanged.

### Pipeline and supervisor

When `output.label_filter` is non-empty, the camera pipeline gains the same
optional `appsink` branch from `det.` that metadata uses (only once, even if
`output.metadata` is also enabled). The native box overlay, `tensor_if` score
gate, `compositor`, `jpegenc`, and `multifilesink` stay in place, so drawing and
score gating are unchanged.

Filtering happens on completed frames in the camera supervisor:

- Both naming modes write `frame_pending%08d.jpg` with `index=1
  post-messages=true` when label filtering is active. The sink still writes
  JPEGs natively; Rust never touches the JPEG bytes.
- The supervisor decodes detection samples with the same Rust decoder and PTS
  queue as metadata. On each `GstMultiFileSink` completion message, it matches
  the saved buffer's PTS to the decoded detections.
- A frame is kept when at least one detection above the configured threshold
  has an allowed class/label. Keep means a collision-safe rename to the final
  name: `frameNNNNNNNN.jpg` in counter mode (from the next free counter index)
  or the UTC timestamp name in timestamp mode. A matching `.json` sidecar is
  written afterwards when `output.metadata = true`.
- A frame with no allowed detection is discarded by removing its pending JPEG.
  It does not consume a counter number and gets no sidecar.
- Counter finalization uses the same collision rules as timestamp renaming: an
  existing frame or sidecar name advances the index instead of overwriting.
- Pending files are removed at startup when the mode is timestamp or label
  filtering is active. Pruning ignores pending files and removes sidecars with
  the final frames it deletes.
- Label filtering is frame-level. All detections at or above the threshold
  remain drawn on the JPEG and listed in the metadata sidecar; filtering only
  decides whether the frame is saved. Filtered-out frames may be briefly
  written under their staging pending name before the supervisor removes them;
  they never appear under a final counter or timestamp name.

The metadata sidecar uses the same pairing and collision rules as before. The
only change is that it is written after the filter accepts the frame and the
final name is chosen.

## Consequences

Positive:

- Reuses the C1 Rust detector decoder and the existing appsink/tensor handling
  without a new GStreamer plugin or C ABI dependency.
- Native drawing, score gating, JPEG encoding, and sink writing remain the media
  path; Rust only reads detector tensors and manages file names/discards.
- Existing counter/timestamp naming, metadata sidecars (still off by default),
  cooldowns, caps, retention, and restart/mode-transition safety are preserved.
- Unknown labels and unsupported decoder modes fail fast at startup.
- Rejected frames never reach final names, do not create counter gaps, and do
  not create sidecars.

Negative:

- Label filters inherit the decoder-mode coupling of C1: a new decoder mode
  needs a Rust decoder addition before metadata or label filters accept it.
- Non-matching frames still pass through `jpegenc` and are written to a staging
  file before the supervisor removes them, so they cost some encode/write work.
- The filter is frame-level, not box-level; it does not hide boxes of other
  labels in a saved frame.
- Finalization depends on the `GstMultiFileSink` completion message and the
  appsink PTS pairing, like timestamp names and metadata sidecars.

## Alternatives Considered

### A native `tensor_if` label expression

`tensor_if` compares one scalar at a fixed tensor position. Class IDs are a list
of per-detection values, so a general set of allowed labels cannot be expressed
without a custom callback or plugin. A custom `tensor_if` callback would add a
C ABI/FFI dependency and run decoding in a streaming-thread callback, which
conflicts with the thin-supervisor design and is harder to build without
NNStreamer development libraries.

### Writing filtered JPEGs from Rust

Reading the annotated video through an appsink and writing JPEGs or copying
JPEG buffers in Rust would make filtering happen before the file exists, but it
moves media/JPEG bytes into Rust and duplicates the proven native
`jpegenc`/`multifilesink` path. The staging-and-rename approach keeps the
native writer and only decides which completed files survive.

### Filtering boxes inside the drawing decoder

Hiding non-matching boxes in the overlay would need changes to NNStreamer's
bounding-box decoder or a Rust drawing path. A4 only needs to bound which
frames are saved, so the overlay and metadata stay faithful to all detections
above the threshold.

## Follow-up

- Done: `output.label_filter` validation, rendered pipeline coverage, decode
  matching, staging finalization, discard behavior, restarts, mode transitions,
  metadata interaction, and pruning/cap interaction are covered by unit and
  CPU integration tests.
- Extend `src/metadata.rs` when a new `detector.decoder_mode` is added; the same
  decoder addition enables both `output.metadata` and `output.label_filter` for
  that mode.
