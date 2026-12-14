# ADR 0009: Per-Camera Statistics

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0003](0003-thin-rust-supervisor.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0006](0006-structured-detection-metadata.md)
  - [ADR 0007](0007-label-filters.md)
  - [ADR 0008](0008-raw-frames.md)
  - [ADR 0010](0010-events-and-metrics.md)

## Context

Roadmap item B2 asks for per-camera counters for frames in, dropped frames,
detections, and latency, with clear status output. Phase 1 has one pipeline per
camera and a shared detector ([ADR 0001](0001-one-pipeline-per-camera.md)), so
each camera's supervisor thread can read its own elements without any shared
mutable state or routing.

The native chain already exposes several useful numbers:

- `videorate name=rate` has `in`, `out`, `drop`, and `duplicate` counters on the
  detection branch and already supplies the stall detector's `in` counter.
- `videorate name=save_rate` has `drop` on the save branch, covering save-rate
  and cooldown drops.
- `queue` elements expose `current-level-buffers`.
- `tensor_filter` with `latency=1` keeps the average latency over its recent 10
  inferences in microseconds in the readable `latency` property.
- `multifilesink` exposes base-sink `stats` with a `rendered` count.

The native elements do not expose a detection count, nor do they expose a
counter for frames rejected by the Rust label filter or frames removed by
pruning. Recomputing those from files on disk would be racy and would confuse
per-run events with cumulative totals.

## Decision

### Configuration and defaults

Add `supervision.stats_interval_seconds` with a default of 60 seconds. A value
of `0` disables statistics logging and the extra statistics work. The
one-pipeline-per-camera topology and shared detector do not change.

```toml
[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60    # periodic per-camera stats logs; 0 disables
```

Statistics are logged periodically at this interval while the camera is
streaming, and once when the pipeline stops or restarts (including EOS). There
is no per-frame logging. The defaults keep the logs quiet enough for a daemon
that runs for days; short runs still emit a final summary.

### Pipeline additions

When statistics are enabled, the rendered camera pipeline adds only native
statistics hooks:

- `tensor_filter name=detector` gets `latency=1` so NNStreamer maintains the
  inference latency property. No other filter behavior changes.
- The annotated and raw `multifilesink` elements are named `frame_sink` and
  `raw_frame_sink` after their existing location/index/options.
- When the detector decoder mode has a Rust decoder, the pipeline includes the
  same `appsink name=metadata_sink` branch used by metadata and label filters,
  even if both features are off. Rust drains this branch and counts decoded
  frames and detections without writing sidecars; `output.metadata` remains the
  only switch for JSON sidecars.
- When the detector decoder mode is not supported by the Rust decoder, no extra
  appsink branch is added and the stats log reports `detections=n/a`. The native
  rate, queue, latency, sink, and pruning counters still work.

In plain counter mode without metadata, label filtering, timestamp naming, or
raw frames, no `post-messages` option is added and staging names are unchanged.
All existing output naming, metadata sidecars, label filters, raw pairing,
cooldowns, caps, retention, and restart safety stay in place.

### Native counters and Rust accounting

A statistics sample combines native element properties with supervisor counts:

| Log field | Source |
|---|---|
| `frames_in`, `frames_out`, `detect_dropped` | `videorate name=rate` properties `in`, `out`, `drop` |
| `save_dropped` | `videorate name=save_rate` property `drop` |
| `dropped` | `detect_dropped + save_dropped + rejected` |
| `saved` | `multifilesink` `stats.rendered` in plain counter mode; accepted finalized frames in supervisor-handled modes |
| `rejected` | label-filter rejections, discarded pending pairs, and failed finalizations in the supervisor |
| `detections` | decoded detections from the reused `metadata_sink` appsink branch; `n/a` without a Rust decoder |
| `latency_ms` | `tensor_filter` property `latency` (microseconds) divided by 1000, or `n/a` before a measurement |
| `queue_max` | highest sampled `current-level-buffers` across the pipeline's `queue` elements |
| `pruned` | frames removed by caps or retention at startup, periodically, or on stop |

The supervisor already reads pipeline properties for stall detection and
already handles finalized frames for timestamp naming, metadata, label filters,
and raw pairs. Reading a few more properties and incrementing counters in that
thread does not add a streaming callback, touch JPEG bytes, or move video
frames into Rust. Detection counting reuses the same small tensor decoder as
ADR 0006; it never maps video or JPEG memory.

`tensor_filter`'s `latency` property is an average over the recent 10
inferences in the element, not end-to-end capture-to-disk latency. Queue depth
is a sampled property, and `queue_max` is the highest sampled value. Native
counters reset when a pipeline is rebuilt, so the supervisor tracks per-run
baselines and adds deltas to cumulative camera totals; a counter reset within a
run is handled by treating values smaller than the previous sample as a fresh
count. Totals are cumulative since the camera supervisor started and survive
pipeline restarts, while `begin_pipeline` resets only the per-run baselines and
the current latency until the new pipeline reports one. Pruning increments
`pruned` without reducing `saved`, and saved annotated/raw pairs count once.
Score-gated frames are not separately counted as dropped because the native
`tensor_if` gate has no counter.

### Log format

Each camera logs one stable key=value line to stderr with the other lifecycle
messages:

```text
pharus[cam0]: stats: frames_in=120 frames_out=10 dropped=110 detect_dropped=108 save_dropped=2 saved=8 rejected=0 detections=15 latency_ms=18.400 queue_max=3 pruned=0
```

Missing detection counts or latency are rendered as `n/a` instead of misleading
zeros. The camera ID prefix matches the existing `pharus[<id>]:` lifecycle
messages.

## Consequences

Positive:

- Native GStreamer/NNStreamer counters do the media-side counting; Rust only
  samples properties and counts supervisor events it already handles.
- Clear periodic and on-stop summaries show frames in, rate/cooldown drops,
  saved/rejected frames, detections, inference latency, queue depth, and
  pruning without noisy per-frame logs.
- Statistics are per camera by construction and survive pipeline restarts
  without shared state.
- Existing output files, naming, sidecars, filters, raw pairing, cooldowns,
  caps, and retention are unchanged. `stats_interval_seconds = 0` restores the
  prior pipeline without statistics hooks.

Negative:

- Detection counts need a supported Rust decoder mode and add one small tensor
  copy/decode per detect frame while statistics are enabled. Unsupported modes
  report `detections=n/a`.
- Latency is inference latency from `tensor_filter`, not full pipeline or
  sensor-to-disk latency. Queue depth is sampled, so brief peaks can be missed.
- The native gate and leaky queues do not expose drop counters, so `dropped`
  covers rate/cooldown/filter drops rather than every possible skipped frame.
- Statistics are in-memory cumulative counters, not a durable metrics store.
  The optional Prometheus endpoint (B4) builds on these counters
  ([ADR 0010](0010-events-and-metrics.md)) and resets them when the daemon
  process restarts.

## Alternatives Considered

### Enable `post-messages=true` everywhere to count saved frames

This would give every saved frame a bus message, but it changes the default
counter pipeline and adds bus traffic in plain mode for no output benefit. The
native `multifilesink` sink statistics already expose the rendered count, and
supervisor-handled modes already count the frames they finalize.

### Counting saved and pruned frames by scanning the output directory

Scanning would be racy while files are being written, would count prior runs or
pruned files unpredictably, and would mix file state with runtime events. The
supervisor sees finalization and pruning events directly.

### Logging each frame

Useful for debugging, but too noisy for long-running cameras and explicitly
outside the requested defaults. Periodic summaries plus a final line provide
status without per-frame logging.

### A Prometheus endpoint now

Originally deferred as roadmap item B4 pending a consumer and dependency
choice. It is now implemented as an opt-in, dependency-free loopback-default
HTTP endpoint over these same B2 counters, fed by the bounded event channel and
in-memory metrics store without changing pipelines or log semantics
([ADR 0010](0010-events-and-metrics.md)).

## Follow-up

- Done: defaults/validation, rendered pipeline hooks, counter/delta and log
  formatting units, budgeted periodic/final daemon logs, restart accumulation,
  pruning accounting, and CPU integration coverage with NNStreamer/asset skips.
- Re-run the latency and throughput figures if NNStreamer changes the
  `tensor_filter` `latency` property or its recent-sample window.
- Done: B3/B4 build on these counters with typed non-blocking events and the
  optional Prometheus metrics endpoint ([ADR 0010](0010-events-and-metrics.md)).
