# ADR 0002: Native NNStreamer Components

- Status: Accepted
- Date: 2026-12-11
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)

## Context

The goal of Phase 1 is to save the frames that contain a detection. The Python
POC already does this with NNStreamer and GStreamer elements: it decodes the
detector's output into box overlays, draws them on the video, and gates
snapshots on the score.

An earlier draft of this project moved the detection decoding into Rust, with an
`appsink` per branch, a frame-matching task, and JSON metadata files. That adds
real code, and its main benefit (structured data) is not part of the Phase 1
goal. Optional UTC timestamp names use the native sink's completion message and
a small Rust rename handler instead ([ADR 0005](0005-saved-frame-output.md)).

## Decision

Use native GStreamer and NNStreamer elements for everything between the camera
and the file. Rust never touches a frame or a tensor.

| Step | Element |
|---|---|
| Inference | `tensor_converter`, `tensor_filter` |
| Turn detections into a box overlay | `tensor_decoder mode=bounding_boxes` (`mobilenet-ssd-postprocess`) |
| Draw the overlay on the video | `compositor` |
| Pair detections with the annotated frame | `tensor_mux` |
| Keep only frames with a detection | `tensor_if` |
| Encode and write | `tensor_decoder mode=direct_video`, `jpegenc`, `multifilesink` |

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
- There is no per-label filter and no cooldown (see the roadmap).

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

- No structured data. There is no list of labels or boxes, only the annotated
  JPEG.
- File names are counters by default. UTC timestamp names are optional and use
  a small rename handler on the sink's native completion messages.
- The chain has several moving parts (`compositor`, `tensor_mux`, `tensor_if`)
  whose timing in live pipelines needs checking (RFC risk 4).
- The gate looks at one score only.
- The element options are strings that are easy to get subtly wrong. A Rust
  test compares the rendered pipeline to an expected string to catch changes.

## Alternatives Considered

### Detection decoding in Rust

Read the detector's tensors from an `appsink`, match them to frames by PTS,
decode boxes, and write JPEG plus a JSON sidecar. It gives structured events,
filters, and unit-testable decoding. Deferred to the roadmap (C1, B1), because
none of it is needed to save detection frames.

### `appsink` for the final JPEG only

Let the pipeline gate and encode natively, then pass the JPEG bytes to Rust to
name and write. It would give timestamped names with little code. Not chosen:
`multifilesink post-messages=true` already reports each completed file, so
Rust only renames it ([ADR 0005](0005-saved-frame-output.md)).

### Raw frames without overlay

Simpler pipeline, with no `compositor` and no overlay decoder. Rejected for
Phase 1 because a frame without boxes is much less useful, and the POC already
draws them. Raw frames in addition to annotated ones are on the roadmap (A6).

## Follow-up

- Done: the chain ran on the CPU backend and the Coral, and the saved frames
  were checked for missing or lagging boxes in M2, M3, and Spike 0001.
- Done: template-rendering tests cover sample configs, quoting, the threshold,
  the score index, the file pacing, and the compositor latency.
