# ADR 0017: Object Tracking and Object Lifecycle

- Status: Accepted
- Date: 2026-12-15
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0006](0006-structured-detection-metadata.md)
  - [ADR 0007](0007-label-filters.md)
  - [ADR 0008](0008-raw-frames.md)
  - [ADR 0009](0009-camera-statistics.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0011](0011-sqlite-index.md)
  - [ADR 0016](0016-motion-gating.md)

## Context

Roadmap item C3 asks to correlate decoded detections over time per camera,
assign stable track IDs, and emit deterministic track lifecycle updates. C1
already decodes detector tensors into Rust `Detection` values through the
optional detection `appsink` branch, and C2 can skip detector frames entirely
when a scene is static.

Tracking is opt-in. With tracking disabled (the default), every existing media
pipeline, saved frame, name, sidecar, label filter, raw pairing, cooldown, cap,
retention rule, statistics log, typed event stream, Prometheus series, SQLite
index row, API response, and UI page must remain unchanged.

The tracker must stay small, deterministic, dependency-free, and consistent
with the existing thin-supervisor design: no per-frame streaming callbacks, no
blocking event sends, no new GStreamer elements, and no heavy math or external
tracker dependency. It also has to work with motion gating, where skipped
frames produce no detector frames at all.

## Decision

### Configuration

Add a top-level, opt-in `[tracking]` table, global to the daemon process
(per-camera overrides are not added):

```toml
[tracking]
enabled = false             # default false; disabled leaves pipelines unchanged
iou_threshold = 0.3         # match when IoU >= threshold, in (0, 1]
max_age = 5                 # consecutive missed detection frames tolerated, 0..=1000
min_hits = 2                # matched detection frames required to confirm, 1..=1000
max_tracks = 64             # bounded active tracks per camera, 1..=1024
```

- `Config::validate` validates every field even while tracking is disabled;
  invalid values fail startup with a clear `tracking.*` error.
- `max_age = 0` ends a track on its first missed detection frame.
- The bounds keep per-camera memory and per-frame matching work bounded:
  matching is `O(max_tracks * detections)` and event output per frame is
  bounded by active track transitions plus new tracks.
- All existing configs without a `[tracking]` table continue to parse and
  validate with tracking disabled.

### Where tracking runs

Tracking reuses the existing C1 decoding path and `MetadataCollector`:

- When `tracking.enabled = true`, the pipeline renderer adds the same optional
  `det` -> `appsink name=metadata_sink` branch used by metadata, label filters,
  stats, and indexing, even when all of those other options are off. It does
  not add `post-messages`, staging names, sidecars, or any other output change.
- Tracking requires one of the supported Rust decoder modes
  (`mobilenet-ssd-postprocess`, `yolov5`, `yolov8`, `yolov10`). The daemon
  validates this at startup and the camera supervisor validates it before
  starting a pipeline; an unsupported mode fails clearly with a
  `tracking.enabled` error.
- `MetadataCollector::process_sample` runs on the camera supervisor thread,
  not a GStreamer streaming callback. Every decoded detection frame is passed
  to the camera's `ObjectTracker` in PTS order before it is pushed into the
  frame-matching queue, including detection frames that are later skipped by
  the save rate, cooldown, score gate, or label filter.
- The tracker is created once per camera supervisor and moved into/out of the
  collector across pipeline rebuilds. Track IDs, started/ended/dropped totals,
  and active state therefore behave deterministically across pipeline
  restarts, while the active state is explicitly ended when a pipeline stops
  or seeks.
- Lifecycle updates are sent directly through the existing B3
  `EventPublisher::try_send`; camera supervisors never block on consumers, and
  drops use the existing bounded event-channel counters.

### Matching algorithm

The tracker is a deterministic, dependency-free online IoU tracker:

1. Each active track keeps its class ID, latest matched detection, best
   detection, hit count, and consecutive missed-frame count.
2. For each processed detection frame, candidate pairs are built between
   active tracks and detections with the **same `class_id`** whose normalized
   box IoU is `>= iou_threshold`. IoU uses the normalized `[xmin, ymin, xmax,
   ymax]` boxes, so it is independent of camera resolution.
3. Candidate pairs are sorted by descending IoU, then descending detection
   score, then ascending track ID, then ascending detection index. A greedy
   pass assigns at most one detection per track and one track per detection.
   The ordering makes all tie cases deterministic.
4. Matched tracks reset `missed` to zero, increment `hits`, refresh their
   latest detection and label string, and update the best detection when the
   new score is strictly higher (ties keep the earlier best detection). The
   best detection and its PTS are carried on every lifecycle event for future
   review-item work (C5).
5. An unmatched detection creates a new tentative track with the next
   monotonic ID if `max_tracks` has room. If the bound is reached, the
   detection is not tracked, `dropped` increments, and no event is emitted.
   Existing tracks continue to match and age normally.
6. An unmatched track increments `missed`. A confirmed track moves to `Lost`
   on its first miss and is ended with `Timeout` once
   `missed > max_age` (so `max_age` is the maximum number of consecutive
   missed detection frames tolerated). A tentative track that never confirms
   is ended with `Unconfirmed` under the same rule.
7. A `Lost` track can be reacquired by a later matching detection before it
   ends; it returns to `Confirmed` and emits an `Updated` event.

Class and label rules:

- Matching is keyed by `class_id`; a detection with a different `class_id` is
  never attached to an existing track, even if boxes overlap, and starts a
  new track when capacity permits.
- The label string is refreshed from the latest matched detection (for example
  a label-file alias change), while `class_id` remains the track identity key.
- Duplicate or heavily overlapping detections of the same class are matched
  one-to-one: one may update an existing track, while extras start separate
  tracks or are counted as `dropped` at capacity. They are not merged.
- With only box IoU and class, two same-class objects crossing or fully
  overlapping can swap identities. Distinct boxes keep their IDs through the
  greedy IoU assignment; appearance-based re-identification is out of scope.

### Lifecycle states and events

States:

- `Tentative`: matched on fewer than `min_hits` detection frames.
- `Confirmed`: matched on at least `min_hits` detection frames.
- `Lost`: confirmed track with at least one consecutive missed detection
  frame.
- `Ended`: terminal event state; ended tracks are removed from active memory.

Event kinds and deterministic per-frame ordering:

- `Started`: new tentative track; `Updated` and `Confirmed` follow on the same
  frame when `min_hits = 1`.
- `Updated`: existing track matched a detection (state is `Confirmed` after
  confirmation or reacquisition).
- `Confirmed`: the match reached `min_hits` (emitted after `Updated` on that
  frame, or after `Started` when `min_hits = 1`).
- `Lost`: confirmed track's first missed detection frame.
- `Ended`: track removed from active state, with a reason:
  - `Timeout`: confirmed track missed more than `max_age` detection frames.
  - `Unconfirmed`: tentative track missed more than `max_age` detection
    frames.
  - `Reset`: pipeline seek/restart or a backwards PTS rewind.
  - `Stopped`: pipeline EOS or daemon shutdown.

Within a frame, a PTS rewind first emits `Ended(Reset)` for existing active
tracks; unmatched existing track transitions follow in ascending track-ID
order; new tracks follow in detection order. Every started track eventually
ends and `started == active + ended` holds at every point.

### Aging, motion gating, gaps, and resets

Track aging is defined in **processed detection frames**, not wall-clock time:

- `MetadataCollector` calls `observe_frame` only when a decoded detector
  sample arrives. Empty detection frames (`detections = []`) are still
  processed and age tracks normally.
- Motion-gated skipped frames produce no detector buffers, so they do not call
  `observe_frame` and never age tracks. A static period after a track exists
  therefore does not emit false `Lost` or `Ended` events merely because the
  motion gate kept the detector idle. Large PTS jumps between real detection
  frames also do not age tracks.
- Tradeoff: when motion gating is enabled and an object leaves during a static
  period, the track can remain `active` until another motion-triggered
  detection frame arrives or the pipeline stops/restarts. This is intentional
  and deterministic; wall-clock or skipped-frame aging would end tracks during
  detector idle time.
- On a file loop seek, the supervisor ends active tracks with `Ended(Reset)`
  and clears the detection queue before processing the new loop. Normal EOS or
  shutdown ends active tracks with `Ended(Stopped)`. Pipeline stalls/errors
  that restart the pipeline end active tracks with `Ended(Reset)`.
- If a decoded frame's PTS moves backwards inside the tracker (an unannounced
  seek/discontinuity), active tracks end with `Ended(Reset)` and the new frame
  is processed normally.
- A pipeline restart preserves the tracker's monotonic `next_id` and
  cumulative `started`/`ended`/`dropped` totals while resetting active state.
  A daemon restart creates a new tracker, so IDs restart from 1 per camera.
- Appsink gaps or dropped detector frames are simply absent detection frames;
  they do not synthesize timeouts. Tracking still consumes every sample
  delivered to the collector before the existing PTS queue evicts entries, so
  tracking is not coupled to saved-frame pairing.

### Bounded memory and capacity

Active tracks live in a `BTreeMap<u64, Track>` capped at `max_tracks` per
camera. Each track stores only its latest and best detections, so memory is
bounded by `O(max_tracks)` and per-frame events are bounded. When the cap is
reached, new unmatched detections are dropped and counted as
`tracking_dropped`; existing tracks age and end normally, freeing capacity for
future IDs.

### Typed events and observability

Add a typed event variant:

```rust
DaemonEvent::TrackLifecycle {
    camera_id: String,
    event: pharus::TrackEvent,
}
```

`TrackEvent` contains `track_id`, `kind`, `state`, `pts_ns`, `label`,
`class_id`, `hits`, `missed`, `detection` (present on `Started`, `Updated`, and
`Confirmed`), `best_detection`, `best_pts_ns`, and `reason` (present on
`Ended`). Events preserve order through the existing bounded non-blocking
channel; queue pressure increments the existing event drop counters rather
than blocking the camera.

Additive statistics use the existing optional-value pattern from motion
gating:

- `CameraStats.tracking` is `Option<TrackingTotals>` with `active`, `started`,
  `ended`, and `dropped`. It is present only for cameras with tracking
  enabled.
- When present, the existing stats log line appends
  `tracking_active=N tracking_started=N tracking_ended=N tracking_dropped=N`.
  Disabled log lines are unchanged.
- Prometheus adds `pharus_camera_tracks_active` (gauge) and
  `pharus_camera_tracks_started_total`, `pharus_camera_tracks_ended_total`,
  `pharus_camera_tracks_dropped_total` (counters) only for cameras with
  tracking totals. Existing series and semantics are unchanged.
- Stats updates and final summaries carry the cumulative tracker totals
  through the existing event stream. The final summary reports `active = 0`
  after the pipeline-stop/seek end events.

### Persistence, API, and UI boundary

Track lifecycle stays in the typed event stream, stats logs, and Prometheus
metrics. The metadata sidecar schema, SQLite index schema/rows, read-only HTTP
API responses, and embedded web UI are deliberately unchanged:

- Saved-frame output, sidecars, raw siblings, label filtering, naming,
  cooldowns, caps, retention, stats cadence, and index rows behave exactly as
  before; no tracking data is written to disk.
- Avoiding index/API/UI changes preserves the existing v1 SQLite schema and
  all existing API/UI JSON shapes and `web/dist` assets. Track IDs are
  per-supervisor and not persisted, so storing them in the index would create
  cross-restart identity ambiguity.
- Future roadmap item C5 (review items/events) can consume `TrackLifecycle`
  events, `best_detection`, and `best_pts_ns` and define its own persistence
  if needed.

## Consequences

Positive:

- Stable per-camera track IDs and explicit lifecycle events without new
  dependencies, pipeline elements, blocking callbacks, or format changes.
- Disabled tracking is byte-for-byte unchanged for pipelines, logs, metrics,
  events, and index/API/UI behavior.
- Motion-gated static periods do not create false track endings.
- All matching, tie-breaking, lifecycle, reset, and capacity rules are
  deterministic and unit-tested, including synthetic tensor-fed collector
  integration without NNStreamer, a model, or video assets.
- Capacity and event output are bounded; backpressure uses existing bounded
  event counters.

Negative:

- IoU-only matching has no velocity prediction and can swap IDs for
  crossing/full-overlap same-class objects; very fast motion below the IoU
  threshold starts a new track.
- Duplicate detections are not merged; overlapping boxes can create extra
  tentative tracks or consume `dropped` at capacity.
- Detection-frame aging means a lost object can stay active during long
  motion-gated idle periods until a later detection frame or pipeline stop.
- Tracking configuration is global to the daemon; per-camera overrides are not
  implemented.
- Track IDs and lifecycle history are not persisted across daemon restarts,
  and track events are best-effort over the existing bounded channel.
- Tentative tracks emit `Started` before `Confirmed`; consumers that only care
  about confirmed objects should filter on `Confirmed`/`TrackState::Confirmed`
  and `min_hits`.

## Verification

- Unit tests in `src/tracking.rs` cover disabled no-op behavior, stable IDs
  across movement, IoU threshold sensitivity, class/label mismatch, multiple
  objects, crossing/overlapping boxes, duplicate detections, empty frames,
  tentative/confirmed/lost/ended transitions, timeout/unconfirmed endings,
  bounded capacity and dropped counts, PTS gaps without aging, finish/reset,
  PTS rewinds, monotonic IDs across resets, and deterministic repeated runs.
- Config tests cover defaults, parsing, validation bounds, types, and unchanged
  example configs. Pipeline tests cover byte-identical disabled rendering,
  tracking-only appsink addition without post-messages/staging, and tracking
  combined with motion gating/score gates.
- Synthetic `appsrc` -> `metadata_sink` integration tests feed SSD tensors
  through `MetadataCollector` without NNStreamer/model/video assets and assert
  ordered lifecycle events, ignored detection gaps, timeout, seek/restart
  reset, stop endings, and monotonic IDs.
- Camera/integration tests with the CPU model and synthetic clips assert
  disabled tracking adds no events and leaves stats unchanged, enabled
  tracking emits ordered lifecycle events and final tracking totals without
  sidecars, looping file seeks end tracks and continue with new IDs, and a
  motion-gated static clip emits no track events. All CPU integration tests
  skip cleanly when the model or NNStreamer elements are unavailable, and the
  motion tests also skip when the CPU model is unavailable.
