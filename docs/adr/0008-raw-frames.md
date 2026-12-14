# ADR 0008: Raw Frames

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0006](0006-structured-detection-metadata.md)
  - [ADR 0007](0007-label-filters.md)

## Context

Roadmap item A6 asks for raw, unannotated frames in addition to the annotated
detection frames. Phase 1 draws boxes into every saved JPEG, which is useful for
review but loses the clean frame for later processing.

The source branch already carries the clean frame at the configured output size
before `compositor` draws the overlay. The saved annotated frame is gated by the
detector score (when enabled), repeated at the save rate/cooldown, and may be
filtered by labels in Rust. Raw frames must correspond to exactly the same
saved frames, not every source frame or every frame that failed a gate.

## Decision

### Configuration and naming

Add `output.raw_frames`, a boolean that defaults to `false`. The default keeps
the existing pipeline, files, staging, sidecars, names, cooldowns, caps,
retention, and metadata unchanged.

When `output.raw_frames = true`, each saved annotated frame `<stem>.jpg` gets a
sibling raw frame `<stem>_raw.jpg` in the same camera directory:

```text
frame00000001.jpg       + frame00000001_raw.jpg
frame_20261213T161845.123456789Z.jpg
                        + frame_20261213T161845.123456789Z_raw.jpg
frame_20261213T161845.123456789Z_1.jpg
                        + frame_20261213T161845.123456789Z_1_raw.jpg
```

- `raw_frame_path` adds `_raw` before `.jpg`; raw names parse back to the same
  counter number or UTC timestamp, including collision suffixes.
- Counter start-index scanning includes raw counter frames and raw sidecars so a
  restart or mode switch cannot choose a number that would overwrite an orphan.
- When `output.metadata = true`, each raw JPEG also gets its matching
  `<raw-stem>.json` sidecar with the same schema, UTC timestamp, and detections
  as its annotated sibling. Metadata remains off by default, in which case raw
  frames have no sidecars either.

### Native pipeline branch

The raw branch never touches the annotated overlay. With raw frames enabled,
the pipeline adds:

```text
raw. ! queue leaky=downstream ... ! videorate name=save_rate_raw drop-only=true
     ! video/x-raw,framerate=<save rate> ! tensor_converter
     ! queue leaky=downstream ... ! mux.sink_2
```

The annotated save branch remains on `mux.sink_1`, and the detector tensors stay
on `mux.sink_0`. The mux now carries the annotated frame tensor at
`output_tensors` and the raw frame tensor at `output_tensors + 1`.

- With a detector score gate, `tensor_if` still compares the score tensor and
  picks both the annotated and raw frame tensors (`then-option=N,N+1`) on a
  passing frame; `tensor_demux` splits the two selected tensors onto `src_0`
  (annotated) and `src_1` (raw).
- With no score gate (for example YOLO), `tensor_if` is not needed: `tensor_mux`
  pairs the annotated and raw video branches, and `tensor_demux` picks
  `output_tensors` and `output_tensors + 1` directly.
- Each demuxed branch keeps its native `tensor_decoder mode=direct_video`,
  `jpegenc`, and `multifilesink`. The raw branch has no `compositor` and no
  bounding-box overlay.
- Both branches share the save rate/cooldown because each has a `videorate`
  configured with the same target rate and `tensor_mux` pairs them by PTS with
  the detector tensors.

### Staging, pairing, and supervisor handling

Raw frames need to stay paired with the annotated frame through label
filtering, timestamp naming, restarts, and collisions. When raw frames are
enabled, both multifilesinks write staging files with completion messages in
both naming modes:

```text
frame_pending%08d.jpg       (annotated)
frame_pending%08d_raw.jpg   (raw)
```

The supervisor pairs the two `GstMultiFileSink` completion messages by the
saved buffer PTS in a bounded pending map (256 frames). Once both halves arrive:

- It decodes/matches detections once for the frame (when metadata or label
  filtering is active). If a label filter rejects the frame, both pending files
  are removed, no counter number is consumed, and no sidecars are written.
- Otherwise it renames both files together with collision-safe pair helpers.
  Counter mode assigns the next free `frameNNNNNNNN.jpg` index, considering
  existing annotated/raw frames and both sidecar names; timestamp mode chooses
  the next free `frame_YYYYMMDDTHHMMSS.NNNNNNNNNZ[_n].jpg` suffix considering
  the raw sibling and both sidecars. A failed second move rolls the first move
  back where possible.
- Sidecars, when enabled, are written after the final pair names are chosen, so
  annotated and raw sidecars share the frame timestamp and detections.
- Stale annotated/raw pending staging files are removed at startup when raw
  frames, timestamp naming, or label filtering is active. Pending files are
  never treated as saved frames.

### Caps, retention, and restarts

Pruning treats an annotated JPEG and its `_raw.jpg` sibling as one logical
frame for `max_files_per_camera` and `retention_days`. Deleting a frame removes
the annotated JPEG, its raw sibling, and both matching `.json` sidecars. An
orphan raw frame is also managed by name/time so it does not grow forever or
collide on restart. Unrelated files and pending files are not touched. Counter
numbering advances once per saved pair and resumes after the highest existing
annotated/raw counter or sidecar.

The media path is still entirely native: Rust does not map video frames or JPEG
bytes. Rust only reads the existing detector tensors when metadata/label
filtering is active and renames/removes completed staging files and writes
sidecars in the camera supervisor thread.

## Consequences

Positive:

- Raw and annotated frames are produced in the same per-camera pipeline from
  the same source frame and gate decision; no routing or second pipeline.
- The raw branch is native GStreamer/NNStreamer: no overlay, no Rust encoding,
  and no custom plugin.
- Existing behavior is unchanged when `raw_frames = false` (the default).
- Pair naming, sidecars, label filtering, restarts, mode transitions, caps, and
  retention stay consistent and collision-safe.

Negative:

- Every saved frame is encoded and written twice (annotated and raw), doubling
  JPEG encode/write work and disk use while enabled. Disk caps count logical
  frames, so the byte/file footprint is up to twice the cap plus sidecars.
- Raw mode always uses pending staging and completion messages, even in counter
  naming mode without metadata/filtering, so the supervisor performs the final
  counter rename.
- Label filtering remains frame-level; rejecting a frame removes both its
  annotated and raw staging files.
- Pairing depends on the `GstMultiFileSink` completion PTS and a bounded pending
  map; an incomplete pair left by an abrupt exit is cleaned up as pending on the
  next start.

## Alternatives Considered

### A second raw branch with only its own `videorate`

A branch from `raw.` straight to a second `jpegenc`/`multifilesink` would avoid
`tensor_mux`/`tensor_demux`, but it would save frames that the detector score
gate or label filter rejected, and its cadence could drift from the annotated
branch. Including the raw tensor in the same mux keeps one gate decision and
PTS pairing.

### Saving raw frames from a second pipeline

Rejected: Phase 1 keeps one pipeline per camera with a shared detector. A
second pipeline would duplicate decode/detect work and break the topology.

### Filtering/renaming raw frames independently in Rust

Rejected: independent renames could give annotated and raw frames different
timestamps/counter suffixes or leave one half behind. Pairing completion
messages by PTS and moving/removing the pair together keeps names and sidecars
matched.

## Follow-up

- Done: `raw_frames` config validation, rendered pipeline coverage for gated and
  ungated detectors, raw parsing/renaming/pruning units, and CPU integration
  tests for pairing, metadata, label filtering, restarts, naming transitions,
  caps, and retention.
- Per-camera statistics count an annotated/raw pair as one saved frame and keep
  raw naming/pairing unchanged ([ADR 0009](0009-camera-statistics.md)).
- A6 does not change label-filter or metadata decoder requirements; those
  features continue to depend on the same supported detector decoder modes.
