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
reconnect, so numbering continues across restarts. Rust also prunes old frames
before the index is chosen and while the pipeline runs.

### Optional disk and rate limits

The defaults still keep every frame and apply no cooldown. Three optional
output settings bound disk use:

- `max_files_per_camera` keeps the newest N `frame*.jpg` files per camera.
  `multifilesink max-files=N` enforces it within a run; the supervisor also
  prunes at startup, about once a second while capped, and on stop so files
  from earlier runs count too.
- `retention_days` deletes frames older than the given age at startup, every
  60 seconds while running, and on stop.
- `cooldown_seconds` lowers the save branch's `videorate` target to one frame
  every N seconds, so saved frames keep that minimum gap while detection and
  display stay at `detect_fps` and the source rate.

Only `frameNNNNNNNN.jpg` files are touched. The README warns about unlimited
operation and recommends a low `detect_fps`.

## Consequences

Positive:

- Native, with no custom writer.
- Restarts never overwrite earlier frames.
- Simple to browse and to delete by hand.

Negative:

- Counters do not say when a frame was taken, only the order.
- No labels or scores outside the picture.
- The daemon is only safe to leave running unattended when at least one disk
  limit is configured.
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

Native and cheap, but it only knows the files written by the current run.
Implementation combines it with a Rust scan on startup, periodically, and on
stop, so older files are covered without a custom writer (roadmap A1 and A2).

## Follow-up

- Done: `multifilesink index=` continues the numbering after a restart, and the
  start-index tests cover empty, missing, and populated directories.
- Done: optional per-camera caps and age retention scan the output tree and
  are covered by unit tests and a daemon lifecycle test.
- Done: optional `cooldown_seconds` lowers only the save branch's `videorate`
  target, with a rendering unit test and a CPU pipeline test.
