# ADR 0005: Saved-Frame Output

- Status: Accepted
- Date: 2026-12-11
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)

## Context

The goal of Phase 1 is to save the frames that contain a detection. The Python
POC wrote them with `multifilesink location="<camera>/frame%d.jpg"`. Issues
with that:

- the counter restarts at 0 on every start, so a restart overwrites earlier
  frames;
- the output directory has to exist already, and `multifilesink` does not create
  it;
- there is no limit on disk use.

## Decision

### Layout

```
<root>/<camera-id>/frame00000001.jpg
<root>/<camera-id>/frame00000002.jpg
...
```

- One directory per camera, named by the camera ID (validated in config).
- File names are zero-padded counters (`frame%08d.jpg`).
- JPEGs are the annotated frames: boxes are drawn in. The size is the camera's
  configured `width` and `height`. Quality is `jpeg_quality`.
- There is no metadata file. The capture time is the file's modification time,
  accurate to the pipeline latency.

### Starting index

Before each pipeline start, Rust creates `<root>/<camera-id>/` if needed, finds
the highest existing `frameNNNNNNNN.jpg`, and passes `index = highest + 1` (or
`1` when the directory is empty) to `multifilesink`. `multifilesink` uses the
index as-is for the first file, so starting at `1` produces
`frame00000001.jpg`, not `frame00000000.jpg`. This also applies after a
reconnect, so numbering continues across restarts. It is the only disk work in
Rust, and it happens before streaming starts.

### No cap, no cooldown

Phase 1 does not limit disk use and does not throttle saves. While an object
stays in view, every detect frame is saved. The README warns about this and
recommends a low `detect_fps`. The disk safeguards are the first items of the
[roadmap](../roadmap.md).

## Consequences

Positive:

- Native, with no custom writer.
- Restarts never overwrite earlier frames.
- Simple to browse and to delete by hand.

Negative:

- Counters do not say when a frame was taken, only the order.
- No labels or scores outside the picture.
- The daemon is not safe to leave running unattended for long.
- A busy camera can write many files into one directory. Date-based folders are
  on the roadmap (A5).

## Alternatives Considered

### Timestamped names

Needs either a Rust writer behind an `appsink` or renaming from
`multifilesink`'s messages. Deferred (roadmap A5).

### A JSON sidecar next to each JPEG

Needs the detections as data, which means tensors in Rust. Deferred (roadmap B1
and C1).

### A new directory for each run

Avoids the index scan, but spreads one camera's frames over many directories
and makes later retention harder.

### A cap with `multifilesink max-files`

Native and cheap, but it only knows the files written by the current run, so
older files would remain. Listed in the roadmap (A1) together with retention
(A2).

## Follow-up

- Done: `multifilesink index=` continues the numbering after a restart, and the
  start-index tests cover empty, missing, and populated directories.
- Revisit the layout when the first disk safeguard is added.
