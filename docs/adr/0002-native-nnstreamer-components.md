# ADR 0002: Native NNStreamer Components

- Status: Accepted
- Date: 2026-12-11, revised 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs: [ADR 0006](0006-structured-detection-metadata.md), [ADR 0007](0007-label-filters.md), [ADR 0008](0008-raw-frames.md), [ADR 0009](0009-camera-statistics.md), [ADR 0010](0010-events-and-metrics.md)

## Context

The goal of Phase 1 is to save the frames that contain a detection. The Python
POC already does this with NNStreamer and GStreamer elements: it decodes the
detector's output into box overlays, draws them on the video, and gates
snapshots on the score.

An earlier draft of this project moved the detection decoding into Rust, with an
`appsink` per branch, a frame-matching task, and JSON metadata files. That adds
real code, and its main benefit (structured data) was deferred. Optional UTC
timestamp names use the native sink's completion message and a small Rust
rename handler instead ([ADR 0005](0005-saved-frame-output.md)).

Structured metadata (roadmap C1/B1) and label filters (roadmap A4) are now
available as opt-in features. To keep the native media path unchanged, they
share one small `appsink` branch from the detector output and decode the
detector's tensors in Rust when `output.metadata = true` or
`output.label_filter` is set ([ADR 0006](0006-structured-detection-metadata.md),
[ADR 0007](0007-label-filters.md)). Optional raw frames (roadmap A6) add another
native branch without the overlay, paired with the annotated frame through
`tensor_mux`/`tensor_demux` and written by a second `jpegenc`/`multifilesink`
([ADR 0008](0008-raw-frames.md)). Per-camera statistics prefer native element
properties (`videorate` in/out/drop, queue levels, `tensor_filter` latency
profiling, and `multifilesink` sink stats) and reuse the detection appsink only
for detection counts ([ADR 0009](0009-camera-statistics.md)).

## Decision

Use native GStreamer and NNStreamer elements for everything between the camera
and the file. Rust never touches a video frame or JPEG. When optional
`output.metadata` is enabled, Rust reads only the detector's output tensors
through a separate leaked `appsink` branch and writes a JSON sidecar or decides
whether a staged frame is kept; the native chain still draws boxes, gates
frames, encodes, and writes the JPEG.

| Step | Element |
|---|---|
| Inference | `tensor_converter`, `tensor_filter` |
| Turn detections into a box overlay | `tensor_decoder mode=bounding_boxes` (`mobilenet-ssd-postprocess`) |
| Draw the overlay on the video | `compositor` |
| Pair detections with the annotated frame | `tensor_mux` |
| Keep only frames with a detection | `tensor_if` |
| Encode and write | `tensor_decoder mode=direct_video`, `jpegenc`, `multifilesink` |
| Optional structured metadata and label filters | `appsink` on `det.` + Rust tensor decoding; JPEGs stay native ([ADR 0006](0006-structured-detection-metadata.md), [ADR 0007](0007-label-filters.md)) |
| Optional raw frames | Source branch before overlay + `tensor_mux`/`tensor_demux` + second native `jpegenc`/`multifilesink` ([ADR 0008](0008-raw-frames.md)) |
| Per-camera statistics | Native `videorate` counters, queue levels, `tensor_filter latency=1`, `multifilesink` stats; appsink tensor decoding only for detection counts ([ADR 0009](0009-camera-statistics.md)) |
| Optional SQLite index | Off the media path: supervisor events carry finalized filenames and decoded detections to a bounded writer thread; pipelines only add completion messages and the existing detection appsink when enabled ([ADR 0011](0011-sqlite-index.md)) |

The chain is taken from the Python POC, with these changes:

- the pipeline string is generated from config, with no hard-coded values;
- the model's output order comes from config instead of a `pycoral` check at
  startup (see [ADR 0004](0004-detector-backends-and-hardware.md));
- the saved frame size is fixed with `videoscale`, so the overlay size always
  matches the video;
- the model-sharing key is added for backends that support it
  ([ADR 0001](0001-one-pipeline-per-camera.md)).

### The threshold

The threshold is configured once. It is applied by two elements, with values
derived from the same config entry:

- `tensor_decoder` (option 3) takes a whole percentage and decides which boxes
  are drawn;
- `tensor_if` takes a float and decides whether the frame is kept.

The POC set these two separately. Pharus renders both from `score_threshold`.
The decoder percentage is derived by rounding, with a small epsilon, rather
than by testing for an exact floating-point multiple of `0.01`.

### Known limits of the native gate

- `tensor_if` compares only the first value of the scores tensor. This is right
  only if the detector sorts its output by score, highest first. The spike
  checks it.
- The index of the scores tensor depends on the model's output order. Pharus
  derives it from `output_order` (the third number).
- The native gate has no per-label filter. Optional `output.label_filter`
  applies allowed labels in Rust using the same decoded detections; optional
  cooldown uses `videorate` on the save branch ([ADR 0007](0007-label-filters.md)).

## Consequences

Positive:

- Very little Rust code, and none on the media path.
- No per-frame callbacks, no frame copies, no correlation logic. The only
  streaming-thread callback is the short `pad-added` closure that links the
  decoder's video pad.
- Detections and frames are paired by timestamp inside NNStreamer and
  GStreamer, in a chain that already ran on the target.
- A faster path to a working demo.

Negative:

- Structured data and label filtering are optional and decoded in Rust on a
  separate `appsink` branch; they are not available by default, and each
  supported decoder mode has a matching Rust tensor decoder.
- Raw frames are optional and double JPEG encode/write work and disk use while
  enabled; staging and pair finalization add supervisor file bookkeeping.
- File names are counters by default. UTC timestamp names are optional and use
  a small rename handler on the sink's native completion messages.
- Optional metadata and label filtering add one small tensor-copy per detection
  frame and depend on NNStreamer's tensor caps and buffer layout. Filtered
  frames are staged as pending JPEGs before the supervisor keeps or removes
  them.
- The chain has several moving parts (`compositor`, `tensor_mux`, `tensor_if`)
  whose timing in live pipelines needs checking (RFC risk 4).
- The gate looks at one score only.
- The element options are strings that are easy to get subtly wrong. A Rust
  test compares the rendered pipeline to an expected string to catch changes.

## Alternatives Considered

### Detection decoding in Rust

Read the detector's tensors from an `appsink`, decode boxes, and write JSON
metadata. It gives structured data and unit-testable decoding. The original
Phase 1 chain did not need it, so it was deferred. It is now adopted only for
the opt-in JSON sidecar ([ADR 0006](0006-structured-detection-metadata.md)):
Rust still does not encode or write JPEG frames, and the native gate, overlay,
and sink stay in place. Removing the detector decoding from the main media path
was the key choice that kept Phase 1 small.

### `appsink` for the final JPEG only

Let the pipeline gate and encode natively, then pass the JPEG bytes to Rust to
name and write. It would give timestamped names with little code. Not chosen:
`multifilesink post-messages=true` already reports each completed file, so
Rust only renames it ([ADR 0005](0005-saved-frame-output.md)).

### Raw frames without overlay

Simpler pipeline, with no `compositor` and no overlay decoder. Rejected for the
original Phase 1 because a frame without boxes is much less useful, and the POC
already draws them. Optional raw frames in addition to the annotated ones are
now implemented as a second native branch ([ADR 0008](0008-raw-frames.md)).

## Follow-up

- Done: the chain ran on the CPU backend and the Coral, and the saved frames
  were checked for missing or lagging boxes in M2, M3, and Spike 0001.
- Done: template-rendering tests cover sample configs, quoting, the threshold,
  the score index, the file pacing, and the compositor latency.
- Done: optional structured metadata uses an `appsink` branch and Rust tensor
  decoding without moving frames or JPEGs into Rust
  ([ADR 0006](0006-structured-detection-metadata.md)).
- Done: optional label filters reuse that decoder and keep native drawing, score
  gating, encoding, and sink writing ([ADR 0007](0007-label-filters.md)).
- Done: optional raw frames save an unannotated sibling from a native branch
  through the same gate, encoding, and sink path ([ADR 0008](0008-raw-frames.md)).
- Done: typed events and the optional Prometheus endpoint observe supervisor and
  B2 counters off the media path without adding streaming callbacks
  ([ADR 0010](0010-events-and-metrics.md)).
- Done: the optional SQLite index consumes the typed event stream off the media
  path on a separate bounded writer thread ([ADR 0011](0011-sqlite-index.md)).
