# ADR 0011: Optional SQLite Index

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0003](0003-thin-rust-supervisor.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0006](0006-structured-detection-metadata.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0012](0012-http-query-api.md)
  - [ADR 0013](0013-api-images-metrics-cursors.md)
  - [ADR 0014](0014-web-ui.md)

## Context

Roadmap item E1 asks for a SQLite index of saved frames and detections, built
from the typed event stream (B3). Saved JPEGs and optional JSON sidecars are
the durable source on disk, but answering questions such as “which frames
contained a person and when” requires walking camera directories and parsing
sidecars. An embedded database gives a durable, queryable history without
adding a server.

The event channel already provides ordered, typed events with non-blocking
`try_send` ([ADR 0010](0010-events-and-metrics.md)). Its existing `FrameSaved`
event carried only the camera ID, filename, and raw filename, and plain counter
mode without metadata, label filters, timestamp naming, or raw frames emitted
no per-frame saved events at all. The index therefore needs richer saved-frame
events and a way to track frames removed by pruning, while keeping the media
path native and camera supervisors non-blocking.

## Decision

### Configuration and defaults

Add an `[index]` table:

```toml
[index]
enabled = false                    # optional SQLite index; default false
path = "pharus-index.sqlite3"      # database file; created only when enabled
```

- The feature is off by default. With `enabled = false`, no database file is
  created and pipelines, output names, sidecars, stats, events, metrics, and
  pruning behave exactly as before.
- `index.path` must not be empty and must not be a directory. Missing parent
  directories are created when the index is opened. Failure to create the
  directory, open the database, configure SQLite, initialize the schema, or
  read an unsupported schema version fails startup with the path in the error.
- When enabled, the detector decoder mode must be one of the Rust-supported
  modes (`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, `yolov10`). An
  unsupported mode fails startup before camera supervisors start.
- Indexing does not require `output.metadata = true` and never writes sidecars;
  metadata sidecars remain opt-in output.

### Pipeline and supervisor events

When the index is enabled, the camera supervisor:

- adds the same single detection `appsink` branch used by metadata, label
  filters, and statistics so it can decode detections for each saved frame;
- enables `post-messages=true` on the counter `multifilesink` (staged modes
  already do) so every saved frame produces a completion message;
- omits `multifilesink max-files` so the supervisor performs caps and retention
  pruning itself and emits an event for every removed frame.

`DaemonEvent::FrameSaved` is extended with `timestamp_unix_ns`, `width`,
`height`, and decoded `detections`. The timestamp uses the same file-completion
time as sidecars and timestamp names. A new `DaemonEvent::FramePruned` carries
`camera_id` and the removed filename, including annotated/raw pruning under
caps and retention. These prune events are emitted only when indexing is
enabled so existing event traffic and metrics behavior stay unchanged at the
default.

Frames rejected by a label filter, frames discarded as pending, and failed
renames do not emit `FrameSaved` and are not indexed. An annotated/raw pair is
one `FrameSaved` event with `raw_filename`; label filtering still applies to
the pair.

When indexing is enabled while `supervision.stats_interval_seconds = 0`, stats
log lines remain disabled, but the detection collector and completion messages
needed by the index are active. Existing B2 log format, intervals, metrics
semantics, naming, sidecars, filters, raw pairing, cooldowns, caps, retention,
and restart safety are preserved.

### Event forwarding and bounded queue

The daemon's existing event consumer applies each event to in-memory metrics
state and forwards index-relevant events to an `IndexHandle`. The handle uses a
separate bounded `std::sync::mpsc::sync_channel` (capacity 256) and
non-blocking `try_send`. A full queue or disconnected worker increments
queued/full/disconnected counters instead of blocking the event consumer or a
camera supervisor. Camera threads never touch SQLite.

A dedicated `pharus-index` thread owns the `rusqlite::Connection`. It creates
or opens the database before camera supervisors start, applies events in order,
logs runtime write errors with the database path, and drains the queue on
shutdown. Shutdown stops the event consumer first so all forwarded events are
queued, then stops the index worker, which drains the queue and attempts a WAL
checkpoint, and joins it.

### Schema

The database uses `PRAGMA journal_mode = WAL`, `synchronous = NORMAL`,
`foreign_keys = ON`, a five-second busy timeout, and `user_version = 1`.
Opening a database with another `user_version` fails clearly.

```sql
CREATE TABLE frames (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    camera_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    raw_filename TEXT,
    timestamp_unix_ns INTEGER NOT NULL,
    timestamp TEXT NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    UNIQUE(camera_id, filename)
);

CREATE TABLE detections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    frame_id INTEGER NOT NULL REFERENCES frames(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    class_id INTEGER NOT NULL,
    score REAL NOT NULL,
    box_x INTEGER NOT NULL,
    box_y INTEGER NOT NULL,
    box_width INTEGER NOT NULL,
    box_height INTEGER NOT NULL,
    xmin REAL NOT NULL,
    ymin REAL NOT NULL,
    xmax REAL NOT NULL,
    ymax REAL NOT NULL
);
```

Indexes cover `(camera_id, timestamp_unix_ns)`, `timestamp_unix_ns`,
`detections(frame_id)`, `detections(label)`, and `detections(class_id)`.
`timestamp` is the UTC RFC-3339-like string used by sidecars, derived from
`timestamp_unix_ns`. Inserting a frame and its detections is one transaction;
a duplicate `(camera_id, filename)` is ignored idempotently without duplicating
detection rows. Removing a frame deletes its detection rows through the foreign
key cascade and accepts either the annotated filename or its raw sibling name.

The Rust API exposes `SqliteIndex` (`open`, `record_frame`, `remove_frame`,
`frames`, `frame_count`, `detection_count`, `checkpoint`) and `IndexedFrame`
for tests and future application consumers. No HTTP query API is added in
this step.

### Durability, restarts, and pruning

Rows persist across daemon restarts in the configured database file; a restart
reopens the schema and appends new frames without duplicating existing rows.
Only frames saved while indexing is enabled are added by the event stream; the
index does not scan pre-existing sidecars. Pruning at startup, periodically
while streaming, and on stop emits `FramePruned` for each removed file, which
removes the matching frame row and cascaded detections. With indexing enabled,
native `max-files` is disabled so the supervisor sees those removals; the
supervisor enforces the same cap on startup, about once per second while
capped, and on stop. Pruning never removes unrelated files or database rows.

## Consequences

Positive:

- Saved frames and detections become durable, queryable SQLite rows without
  opening JPEGs or sidecar JSON.
- The media path stays native; camera supervisors remain non-blocking and only
  publish typed events.
- Defaults leave every existing config, file, log, event, and metric unchanged.
- Idempotent inserts, WAL, schema versioning, explicit setup errors, and a
  bounded queue give predictable restart and backpressure behavior.

Negative:

- `rusqlite` with bundled SQLite is a new dependency and adds build time.
- Indexing requires a supported Rust decoder mode and adds the detection
  appsink decode path plus `post-messages` traffic in plain counter mode while
  enabled.
- The index queue is best-effort under backpressure: full/disconnected drops
  are counted by `IndexHandle`, and dropped events can leave gaps until a
  future consumer reconciles or retries.
- Index rows cover only frames saved while enabled; old output files are not
  backfilled. Index database growth follows saved frames; prune events keep it
  aligned with caps/retention.
- Pruning with indexing enabled relies on the supervisor scan rather than
  `multifilesink max-files`, so the cap is checked on the periodic supervisor
  interval rather than synchronously inside the sink.

## Alternatives Considered

### Parsing JSON sidecars on demand

No extra dependency, but it requires `output.metadata = true`, scans every
file for each query, and does not work when metadata is off or files were
pruned. A SQLite index can record detections with metadata off and remain fast.

### In-memory index only

Simple, but loses history on daemon restart and duplicates the metrics store.
E1 explicitly asks for a durable index.

### Writing SQLite directly from the event consumer or camera threads

Writing from camera threads would block supervisors on disk and violate
ADR 0003. Writing large transactions on the single consumer thread could delay
metrics updates and fill the global event queue. A separate bounded index queue
and writer thread isolate disk time from both.

### An external database server

Adds deployment and network failure modes for a single-node camera daemon.
SQLite is embedded, transactional, and sufficient for this workload.

## Follow-up

- Done: config validation, startup failure handling, schema creation/version
  checks, idempotent frame/detection writes, pruning deletion, bounded queue
  drop counters, and graceful drain are covered by unit tests; CPU integration
  tests cover plain counter indexing, restarts, disabled defaults, pruning,
  metadata/raw pairing, and setup failures with the usual skip guards.
- Done: the E3 read-only HTTP query API uses separate read-only SQLite
  connections against this schema without changing camera pipelines or the
  index writer ([ADR 0012](0012-http-query-api.md)).
- Done: [ADR 0013](0013-api-images-metrics-cursors.md) adds opt-in image/raw
  serving resolved from indexed rows, opaque cursor keyset pagination over
  this schema, and API metrics; E1 writer behavior and schema version remain
  unchanged.
- Future E4 UI can consume the E3 HTTP API; revisit sidecar backfill, index
  retention/compaction, and exposing index queue counters in Prometheus if
  long-running deployments need them.
