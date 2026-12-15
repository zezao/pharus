# ADR 0016: Optional Motion Gating

- Status: Accepted
- Date: 2026-12-15
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0006](0006-structured-detection-metadata.md)
  - [ADR 0007](0007-label-filters.md)
  - [ADR 0008](0008-raw-frames.md)
  - [ADR 0009](0009-camera-statistics.md)
  - [ADR 0010](0010-events-and-metrics.md)
  - [ADR 0011](0011-sqlite-index.md)

## Context

Roadmap item C2 asks to run the detector only when something moves. Detector
inference is the expensive stage, especially on the CPU backend and on a shared
Coral model serving several cameras. Skipping `tensor_filter` for static scenes
must be a real optimization: the decision has to happen before the detector
branch, not after inference.

The feature is opt-in. With motion gating disabled (the default), every rendered
pipeline, output file, sidecar, filter, raw frame, statistic, event, metric, and
index row must remain unchanged.

A gated pipeline must also stay live. The raw/display path continues at the
source rate while the detection branch may receive no buffers for long periods.
The compositor, tees, leaky queues, detector model, supervisor restarts, EOS
handling, and shared detector must not deadlock or stall. When motion triggers,
the existing score gate, label filter, raw pairing, naming, cooldown, caps,
retention, stats, events, and indexing behavior must remain the same.

The installed GStreamer runs may not have a suitable motion element. Rather than
silently disabling the feature or depending on an optional external plugin, the
motion decision is implemented as a small built-in Rust GStreamer element using
the existing `gstreamer` bindings and the already-transitive `gstreamer-base`
crate.

## Decision

### Configuration

Add a top-level, opt-in `[motion]` table. It applies to all cameras in the
daemon process (per-camera overrides are not added):

```toml
[motion]
enabled = false                 # default false; disabled leaves pipelines unchanged
analysis_width = 64             # luma analysis width, 8..=320
analysis_height = 48            # luma analysis height, 8..=320
pixel_threshold = 25            # changed-pixel luma delta, 1..=255
min_changed_ratio = 0.02        # changed pixel fraction, 0.0..=1.0
hold_seconds = 2.0              # keep detector active after motion, 0..=300
evaluation_interval_ms = 0      # min PTS interval between diffs; 0 = every frame
```

- `enabled` defaults to `false`. `Config::validate` validates every field even
  while disabled, and invalid values fail startup with a clear `motion.*` error.
- The analysis dimensions bound the per-frame memory and work. The element
  samples the camera RGB frame into a smaller luma frame; it never allocates a
  full-resolution copy.
- `min_changed_ratio = 0.0` still requires at least one changed pixel
  (`max(1, ceil(ratio * pixels))`), and `1.0` requires every analysis pixel to
  change.
- `hold_seconds = 0` is per-frame gating. A positive hold time is hysteresis:
  after `hold_seconds` of no motion, the detector branch stops receiving frames
  again.
- `evaluation_interval_ms > 0` compares frames using buffer PTS instead of
  running the diff on every detection-rate buffer. Between evaluations the
  current hold state is kept. With the default `0`, every detection-rate frame
  is evaluated.
- All example configs and configs without a `[motion]` table continue to parse
  and validate with motion gating disabled.

### Why downscaled luma differencing

Motion is primarily a visible brightness/structure change: moving objects
change edges and regions. Comparing luma (brightness) rather than RGB is
roughly 3x cheaper in bytes and comparisons, is more tolerant of chroma noise
and video compression artifacts, and is sufficient for gating whether a frame
is worth running through the detector. Decoding is done only on the temporary
downscaled analysis copy; the original RGB frame is forwarded unchanged when
motion triggers. Integer luma uses BT.601-style weights
`(77*R + 150*G + 29*B + 128) >> 8` so green contributes most and blue least.

The decision pipeline is:

1. Analyze at the detection rate after `videorate` and downscale by center
   sampling to `analysis_width` x `analysis_height` (default `64x48`, 3,072
   bytes versus ~921,600 RGB pixels at 1280x720). Downscaling bounds CPU and
   memory cost and suppresses small sensor/compression flicker; the tradeoff is
   reduced sensitivity to objects smaller than the analysis sampling grid.
2. Store the first analyzed frame as the baseline and drop it (no previous
   frame to compare).
3. Compare current and previous luma pixels, counting a pixel as changed when
   `abs_diff >= pixel_threshold` (default `25`).
4. Trigger motion only when changed pixels meet
   `max(1, ceil(min_changed_ratio * pixel_count))` (default 2%, 62 of 3072
   pixels). The two thresholds reject isolated noise and small changed areas.
5. Update the baseline to the current frame on every evaluation, so a scene
   change triggers once and does not keep triggering against an old background.
6. On motion, record the buffer PTS and keep triggering while
   `current_pts - last_motion_pts <= hold_seconds` (default 2.0 s). This is
   hysteresis to bridge short gaps/slow motion and avoid detector churn; zero
   means per-frame gating.
7. If `evaluation_interval_ms > 0`, evaluate the diff only at that PTS interval
   and reuse the current hold state between evaluations; zero evaluates every
   detection-rate frame.
8. Reset the baseline and skip the current frame on first frame, dimension or
   caps/format change, `DISCONT` (seek/flush), and backwards PTS rewinds.

The two thresholds have distinct jobs: `pixel_threshold` suppresses per-pixel
noise, while `min_changed_ratio` suppresses small isolated regions. Luma
differencing can miss color-only changes with identical brightness, and global
lighting changes or scene cuts trigger motion (once for a scene cut because the
baseline updates). Those limitations are the cost of a small, portable,
dependency-free gate.

### Built-in motion element and placement

With motion gating enabled, the detect branch inserts the built-in
`motiongate` element after the detection `videorate` and before the detector
`videoscale`/`tensor_converter`/`tensor_filter`:

```text
raw. ! queue ! videorate detect_fps ! motiongate ... ! videoscale
     ! tensor_converter ! tensor_filter ... ! tee det
```

`motiongate` is a Rust `GstBaseTransform` element registered in-process as
`motiongate`. Its pad templates require `video/x-raw, format=RGB`; the existing
source branch already produces that format. Invalid caps fail negotiation with
a clear GStreamer error. `PipelineRunner::build` registers the built-in motion
elements before `gst::parse::launch`, and the daemon also registers them at
startup when `motion.enabled = true`; registration failure fails startup
clearly instead of silently running without gating.

For every incoming detection-rate frame, `motiongate`:

1. downsamples the packed RGB frame by center sampling into an
   `analysis_width` x `analysis_height` 8-bit luma image (BT.601 weights);
2. compares it with the previous analyzed luma image using
   `abs_diff >= pixel_threshold` per pixel;
3. counts changed pixels and requires at least
   `max(1, ceil(min_changed_ratio * pixel_count))` changed pixels;
4. triggers on motion or while the PTS-based hold window from the last motion
   frame remains active;
5. returns GStreamer's dropped-buffer success for skipped frames, so
   `tensor_converter` and `tensor_filter` are never invoked for them, or
   passes the original buffer unchanged for triggered frames.

The first frame, a dimension change, a caps/format change, a buffer with the
`DISCONT` flag (seek/restart), or a backwards PTS rewind resets the baseline and
is skipped deterministically. A later frame is compared against that new
baseline. A scene change therefore triggers once (it is a large luma diff),
updates the baseline to the new scene, and does not trigger forever.

### Fast score gate and liveness

The existing disabled pipeline uses `tensor_if` and `tensor_demux` for score
gating and raw/annotated pairing. Those NNStreamer elements assume at least one
tensor buffer: `tensor_if` can stall preroll/EOS when no buffers arrive, and
`tensor_demux` reports an EOS error if it has never added a source pad. A
static motion-gated clip may produce zero detection buffers for its entire
lifetime, so motion-enabled pipelines cannot use them on the save branch.

Motion-enabled pipelines keep the detector `det.` tee, metadata appsink,
overlay branch, compositor, display/raw video branch, queues, and supervisor
unchanged, but pair saved video frames with detector outputs using
`tensor_mux` plus built-in `scoregate` elements instead:

- The muxed annotated video tensor is placed first (`mux.sink_0`) and the
  detector tensors second (`mux.sink_1`), so `tensor_decoder mode=direct_video`
  decodes the annotated video tensor without `tensor_demux`.
- When the detector score gate is enabled, the muxed tensor stream passes
  through a built-in Rust `scoregate` element before the decoder. Its
  `score-tensor-index` is `gate_score_tensor + 1` because the video tensor is
  first; its `threshold` is the configured score threshold. It reads the first
  value of the indexed tensor memory using the caps' static tensor type and
  drops buffers below the threshold, matching `tensor_if`'s GE comparison.
- With `output.raw_frames = true`, two mux paths pair the same detector `det.`
  tee with an annotated video tensor and a raw video tensor respectively. Each
  path uses the same save rate/cooldown and, when enabled, its own `scoregate`
  (`score_gate` and `score_gate_raw`). The existing supervisor PTS pairing,
  staging, label filtering, sidecars, collision handling, caps, and retention
  continue unchanged.

Consequences for liveness:

- `motiongate` and `scoregate` are `BaseTransform`s with static pads; they
  forward EOS and sticky caps even when zero buffers pass through them.
- `tensor_mux` pairs the always-live annotated/raw video tensor branches with
  the detector tee. When the detector branch is starved, mux emits no frames, so
  no JPEGs, sidecars, index rows, or `FrameSaved` events are produced; leaky
  queues prevent upstream backpressure.
- The raw video branch still feeds the compositor and display path at the
  source rate, including tiled `intervideosink` or per-camera sinks. A static
  source reaches EOS and stops cleanly.
- With motion disabled, the template code path is unchanged and still renders
  the original `tensor_if`/`tensor_demux` pipelines byte-for-byte.

### Observability

`motiongate` exposes read-only GStreamer properties `evaluated-frames`,
`triggered-frames`, and `skipped-frames`. The camera supervisor samples them
with the existing B2 stats mechanism. `CameraStats` gains an optional
`motion = { evaluated, triggered, skipped }` value that is present only when a
pipeline has a motion gate:

- When present, the existing stats log line appends
  `motion_evaluated=N motion_triggered=N motion_skipped=N`. Existing fields,
  cadence, and disabled log lines are unchanged.
- Prometheus adds `pharus_camera_motion_evaluated_total`,
  `pharus_camera_motion_triggered_total`, and
  `pharus_camera_motion_skipped_total` only for cameras with motion stats.
  Existing metric names and semantics are unchanged.
- Stats updates and summaries carry the optional motion totals through the
  existing typed event stream; no new event variant is added.
- `evaluated = triggered + skipped`, where `triggered` includes held frames and
  `skipped` includes the baseline frame. `latency_ms = n/a` and
  `detections = 0` on a static source are observable evidence that
  `tensor_filter` was not invoked.

### Integration with other features

When motion triggers, the frame enters the detector branch and all downstream
features behave as before: the score gate, overlay drawing, metadata appsink,
label filter staging/renaming, raw sibling pairing, naming/collision handling,
cooldown, caps/retention, stats/events, and SQLite index. When skipped, none of
those branches receive a detector frame: no detector inference, no JPEG,
sidecar, raw file, index row, or saved-frame event is produced. The raw/display
video path, caps/retention scans, and other cameras are unaffected.

## Consequences

Positive:

- Static scenes skip `tensor_filter` entirely, including the CPU backend and
  shared Coral work; the check runs before tensor conversion/inference.
- The feature is portable and self-contained: no new runtime plugin package is
  required, and missing/failed registration fails startup clearly.
- Hold time avoids detector churn and catches slow movement after a trigger;
  configurable analysis size/interval lets operators trade sensitivity and CPU
  cost.
- Disabled behavior is byte-for-byte unchanged, including pipelines and logs.
- Motion-enabled scheduling remains liveness-safe for static files, live
  sources, display, raw frames, metadata, filters, and indexing.

Negative:

- Center-sampled luma differencing is intentionally simple. Very small
  objects below the analysis sampling grid, gradual lighting changes, or
  sub-threshold low-contrast motion may not trigger; global lighting changes
  and scene cuts do trigger. Tune `analysis_width`/`analysis_height`,
  `pixel_threshold`, and `min_changed_ratio` for the scene.
- The first frame after start, seek, restart, or caps change is always treated
  as the baseline and is not sent to the detector. With `hold_seconds = 0` a
  single-frame event is detected on the following analyzed frame; hold time
  intentionally extends detector activity to cover short gaps.
- The configuration is global to the daemon; per-camera overrides are not
  implemented. A camera that needs a different sensitivity needs a future
  per-camera config addition.
- Motion-enabled pipelines use custom in-process GStreamer elements and a
  two-mux save path instead of the existing `tensor_if`/`tensor_demux` path.
  This is additive and only selected when motion gating is enabled; it is
  covered by render/integration tests, but the custom elements are part of this
  binary rather than an external plugin.
- `evaluation_interval_ms` uses buffer PTS and reuses the current hold state
  between evaluations, so a very large interval can delay detecting brief events
  between evaluations. The default evaluates every detection-rate frame.
- Static operation produces no `FrameSaved` events or detections by design;
  latency remains `n/a` until a motion-triggered inference occurs.

## Verification

- Rust unit tests cover disabled pass-through, first-frame baseline/static
  frames, noise below threshold, movement, threshold sensitivity, minimum
  changed area, hold time, evaluation interval, dimension/rebaseline changes,
  timestamp rewind, and RGB-to-luma downsampling.
- Pipeline render tests cover byte-identical disabled output, `motiongate`
  placement before `tensor_converter`/`tensor_filter`, custom score gate index
  offsets, metadata/filter/stats/index branches, raw pairing paths, and both
  score-gated and ungated save paths.
- CPU integration tests use synthetic static (`black`) and moving (`ball`)
  clips to show a static clip saves no files/sidecars/index rows or events and
  records zero motion triggers/latency, while a moving clip saves and indexes
  frames with motion counters, and a static display+raw pipeline reaches EOS.
