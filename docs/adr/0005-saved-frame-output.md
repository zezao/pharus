# ADR 0005: Saved-Frame Output

- Status: Accepted
- Date: 2026-12-11, revised 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs: [ADR 0006](0006-structured-detection-metadata.md), [ADR 0007](0007-label-filters.md), [ADR 0008](0008-raw-frames.md), [ADR 0009](0009-camera-statistics.md)

## Context

The goal of Phase 1 is to save the frames that contain a detection. The Python
POC wrote them with `multifilesink location="<camera>/frame%d.jpg"`. Issues
with that:

- the counter restarts at 0 on every start, so a restart overwrites earlier
  frames;
- the output directory has to exist already, and `multifilesink` does not create
  it;
- there is no limit on disk use;
- a counter says when a frame was saved relative to other frames, but not when
  it was captured.

The first three are fixed by the current implementation. Earlier revisions
added optional timestamped names while keeping the counter layout as the
default. This revision adds optional JSON metadata sidecars and optional label
filters with the same collision-safe naming rules
([ADR 0006](0006-structured-detection-metadata.md),
[ADR 0007](0007-label-filters.md)).

## Decision

### Layout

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

- One directory per camera, named by the camera ID (validated in config), for
  both modes. Switching modes does not move or rename old frames.
- Counter names are zero-padded counters (`frame%08d.jpg`). This mode keeps the
  existing behavior: the start index, restart numbering, `multifilesink
  max-files`, retention, and cooldown are unchanged.
- Timestamp names use an ISO-8601-like UTC stamp,
  `frame_YYYYMMDDTHHMMSS.NNNNNNNNNZ.jpg`. The fractional field has nine digits
  (nanoseconds), far more precision than any configured `detect_fps` needs.
  Names sort lexicographically in time order.
- JPEGs are the annotated frames: boxes are drawn in. The size is the camera's
  configured `width` and `height`. Quality is `jpeg_quality`.
- In counter mode the capture time for retention is the file's modification
  time, accurate to the pipeline latency.
- With `output.metadata = true`, each JPEG has a JSON sidecar with the same
  stem and `.json` extension, containing labels/classes, scores, boxes, and a
  UTC timestamp. It is off by default and follows the same naming and collision
  rules in both modes. See [ADR 0006](0006-structured-detection-metadata.md)
  and RFC section 7 for the schema.
- With `output.label_filter` set, both naming modes stage
  `frame_pending%08d.jpg` files. The supervisor keeps frames whose decoded
  detections include an allowed label, renames them collision-safely to the
  counter or timestamp final name, and removes rejected pending files. Counter
  numbers advance only for kept frames, and metadata sidecars are written only
  for kept frames. See [ADR 0007](0007-label-filters.md).
- With `output.raw_frames = true`, each kept frame gets an unannotated sibling
  `<stem>_raw.jpg` in the same directory. Both branches stage as
  `frame_pending%08d.jpg` and `frame_pending%08d_raw.jpg`; the supervisor pairs
  their completion messages by PTS, renames the pair together with matching
  collision suffixes, and removes both if a label filter rejects the frame.
  `output.metadata = true` writes a matching `.json` sidecar for both JPEGs.
  Caps and retention count annotated/raw pairs as one logical frame and delete
  both JPEGs and both sidecars together. See [ADR 0008](0008-raw-frames.md).

### Timestamp accuracy

The timestamp is the UTC wall-clock time when the supervisor handles the
`multifilesink` completion message for the file. That is normally immediately
after `jpegenc` and the file write finish, so it lags the sensor capture by the
decode, detect, overlay, JPEG, and write pipeline latency. It is the
file-completion time, not the camera exposure time. Under a backlog it can be
later by the time the supervisor needs to drain its bus. Millisecond-level
comparisons across cameras are therefore not meaningful; the stamp is for
human browsing and for ordering one camera's frames.

### Timestamp writing and collisions

`multifilesink` can only render a counter in its location template, so the
timestamp mode uses a staging name:

```
multifilesink location=<camera>/frame_pending%08d.jpg index=1 post-messages=true
```

For every written buffer, `multifilesink` posts a `GstMultiFileSink` element
message whose structure contains `filename`, `index`, and `timestamp` (the
buffer PTS). The supervisor handles that message on the pipeline's bus and
renames the file to the UTC name. The message is posted after the file is
closed, and the structure was verified against GStreamer 1.28.2 before this
design was accepted.

- The rename uses a hard link with exclusive creation and falls back to a
  create-new copy, so an existing name is never overwritten even if another
  process left a file with the same timestamp.
- If the base timestamp already exists, the supervisor appends `_1`, `_2`, and
  so on before `.jpg`. A matching companion `.json` sidecar also counts as an
  occupied name, so a sidecar is never overwritten. The parser accepts the
  suffix, so these frames still count for caps and retention.
- On startup, stale `frame_pendingNNNNNNNN.jpg` and
  `frame_pendingNNNNNNNN_raw.jpg` files from an interrupted run are removed
  (timestamp mode, label filtering, or raw frames). Pending files are never
  treated as saved frames.
- On stop, the supervisor drains the remaining bus messages before pruning, so
  the last frame is renamed and flushed.
- Bus messages are handled only by the camera's own supervisor thread. The
  one-pipeline-per-camera topology and the shared detector are unchanged.

### Starting index

Counter mode creates `<root>/<camera-id>/` if needed, finds the highest
existing `frameNNNNNNNN.jpg` (or orphaned `frameNNNNNNNN.json` sidecar), and
passes `index = highest + 1` (or `1` when the directory is empty) to
`multifilesink`. `multifilesink` uses the index as-is for the first file, so
starting at `1` produces `frame00000001.jpg`, not `frame00000000.jpg`. This also
applies after a reconnect, so numbering continues across restarts. When label
filtering or raw frames stage counter frames, the supervisor uses the same
scanned index and collision-safe renames, considering matching sidecars and raw
siblings too, so kept frames continue numbering and rejected frames do not
advance it. Timestamp names do not participate in the counter scan, so switching
to timestamp mode and back never overwrites either kind.

### Optional disk and rate limits

The defaults still keep every frame and apply no cooldown. Three optional
output settings bound disk use in both naming modes:

- `max_files_per_camera` keeps the newest N managed frames per camera. A
  managed frame is either an existing `frameNNNNNNNN.jpg` or a timestamp name
  matching the layout above, including files from earlier runs and from the
  other naming mode. Counter mode uses `multifilesink max-files=N` within a
  run; the supervisor also prunes at startup, about once a second while
  capped, and on stop. Timestamp mode does not use `max-files` because the
  files are renamed after writing; the supervisor prunes at the same points.
- `retention_days` deletes frames older than the given age at startup, every
  60 seconds while running, and on stop. Counter files use their modification
  time; timestamp files use the UTC time encoded in the name.
- `cooldown_seconds` lowers the save branch's `videorate` target to one frame
  every N seconds, so saved frames keep that minimum gap while detection and
  display stay at `detect_fps` and the source rate.

When a managed JPEG is deleted by a cap or retention, its matching `.json`
sidecar is deleted with it. Caps and retention count and order frames, not
sidecars. Only managed frame names are touched. Pending files are removed only
when they match `frame_pendingNNNNNNNN.jpg`; orphan sidecars and unrelated
files are never deleted. The README warns about unlimited operation and
recommends a low `detect_fps`.

## Consequences

Positive:

- Native, with no custom GStreamer writer. Rust only renames completed files.
- Counter mode is unchanged and remains the default.
- Restarts never overwrite earlier frames in either mode, including collisions
  with files left by an earlier run.
- Timestamp names are human-readable, UTC, sortable, and precise enough for the
  configured frame rate.
- Caps and retention cover both naming schemes, so a mode change cannot cause
  unbounded growth in one directory.
- Optional metadata sidecars share the same stems and collision handling, so
  pruning removes them with their frames and restarts never overwrite them.
- Optional label filtering reuses the staging sink and rename handler, so
  rejected frames never appear under final names or consume counter numbers.
- Optional raw frames pair the raw and annotated siblings through staging and
  finalization, keeping names, timestamps, sidecars, caps, and retention
  aligned.

Negative:

- Timestamps are file-completion time, not exposure time, and can lag under a
  backlog.
- A collision suffix keeps the same timestamp but changes the lexical order
  among frames written at the same instant; the suffix is the tie-breaker.
- Timestamp mode relies on the documented `multifilesink` message structure. A
  future GStreamer change would need the message parser updated or the appsink
  fallback below.
- Without `output.metadata`, there are no labels or scores outside the picture.
- The metadata sidecar uses file-completion time like timestamp names, not the
  camera exposure time.
- Label-filtered frames are encoded and written to a staging pending file before
  the supervisor decides to keep or remove them.
- Raw frames double JPEG encode/write work and disk use while enabled, and add
  pending staging even in plain counter mode.
- The daemon is only safe to leave running unattended when at least one disk
  limit is configured. Sidecars add a small per-frame size overhead when
  metadata is enabled.

## Alternatives Considered

### An appsink JPEG writer in Rust

This would let Rust choose the final name and write with `create_new` directly.
It was not chosen because the native `jpegenc` and `multifilesink` path is
already proven, the `GstMultiFileSink` message is stable and documented, and
moving JPEG buffers through Rust would violate the native-first rule for no
functional gain. It remains the fallback if the message contract changes.

### A direct time-based `multifilesink` location

`multifilesink` renders a counter, not `strftime`-style time fields. Writing a
small custom element or patching GStreamer for this is more maintenance than
the message-and-rename handler.

### A JSON sidecar next to each JPEG

Originally deferred because it needs detections as data, which means tensors
in Rust (roadmap B1 and C1). It is now adopted as an opt-in feature
(`output.metadata = true`) with an `appsink` branch and collision-safe sidecar
writing; see [ADR 0006](0006-structured-detection-metadata.md). Counter and
timestamp naming, caps, and retention remain unchanged.

### A new directory for each run

Avoids the index scan, but spreads one camera's frames over many directories
and makes later retention harder.

### A cap with `multifilesink max-files` in timestamp mode

The sink tracks the staging names it wrote, not the final timestamp names, so
its deletion would miss renamed files. The supervisor scan covers earlier runs
and both naming modes instead.

## Follow-up

- Done: `multifilesink index=` continues the counter numbering after a restart,
  and the start-index tests cover empty, missing, and populated directories.
- Done: optional per-camera caps and age retention scan the output tree and
  are covered by unit tests and a daemon lifecycle test.
- Done: optional `cooldown_seconds` lowers only the save branch's `videorate`
  target, with a rendering unit test and a CPU pipeline test.
- Done: optional `output.naming = "timestamp"` writes UTC names through the
  `GstMultiFileSink` message and a collision-safe Rust rename; caps and
  retention recognize both naming styles, and tests cover rendering, parsing,
  uniqueness, restarts, and pruning across a mode change.
- Done: optional `output.metadata = true` writes JSON sidecars with the same
  stems in both modes; sidecars never overwrite existing files and are removed
  with their pruned frames.
- Done: optional `output.label_filter` stages frames for Rust decoding in both
  naming modes; kept frames rename collision-safely and rejected frames remove
  their pending file without advancing counters or writing sidecars.
- Done: optional `output.raw_frames` saves raw siblings with paired staging,
  collision-safe naming, sidecars, caps, and retention.
- Done: periodic per-camera statistics count saved logical frames (raw pairs
  once) and pruned frames without changing saved-frame names or files
  ([ADR 0009](0009-camera-statistics.md)).
