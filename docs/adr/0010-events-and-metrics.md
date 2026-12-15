# ADR 0010: Structured Events and a Prometheus Metrics Endpoint

- Status: Accepted
- Date: 2026-12-14
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs:
  - [ADR 0001](0001-one-pipeline-per-camera.md)
  - [ADR 0002](0002-native-nnstreamer-components.md)
  - [ADR 0003](0003-thin-rust-supervisor.md)
  - [ADR 0005](0005-saved-frame-output.md)
  - [ADR 0009](0009-camera-statistics.md)
  - [ADR 0012](0012-http-query-api.md)
  - [ADR 0013](0013-api-images-metrics-cursors.md)
  - [ADR 0014](0014-web-ui.md)

## Context

Roadmap items B3 and B4 ask for a typed daemon event model with a bounded
non-blocking channel and a small Prometheus-style metrics endpoint. B2 already
collects per-camera counters in each camera supervisor thread
([ADR 0009](0009-camera-statistics.md)), and the one-pipeline-per-camera
topology gives every camera one supervisor thread with no shared pipeline state
([ADR 0001](0001-one-pipeline-per-camera.md)).

Adding observability must not block the streaming path, camera supervision,
shared-detector restarts, or shutdown on a slow consumer or network client.
Existing configurations must also keep their output, files, logs, and statistics
behavior when the new options are at their defaults.

## Decision

### Configuration and defaults

Add a `[metrics]` table:

```toml
[metrics]
enabled = false              # Prometheus-style GET /metrics endpoint
bind = "127.0.0.1:9100"      # loopback IP:PORT by default
event_queue_capacity = 256   # bounded daemon event channel
```

- `metrics.enabled` defaults to `false`, so existing configs remain valid and no
  socket is bound unless the endpoint is explicitly enabled.
- `metrics.bind` defaults to loopback on port 9100. Binding a public interface
  is explicit configuration.
- `metrics.event_queue_capacity` defaults to 256 and must be positive.
- `metrics.bind` must be an `IP:PORT` socket address (`SocketAddr`), including
  IPv6 bracket form. Invalid values fail config validation.
- When the endpoint is enabled, the listener binds before camera supervisors
  are started. A bind failure exits with a clear error containing the configured
  address instead of silently continuing without metrics.
- With metrics disabled (the default), the rendered media pipelines, saved
  files, stats log lines, and stats interval are unchanged. The daemon still
  creates an internal bounded event channel and a lightweight consumer that
  keeps in-memory metrics state; this has no observable output or file effect.

### Typed event model and bounded channel

`src/events.rs` defines a small typed `DaemonEvent` model:

| Event | Meaning |
|---|---|
| `CameraState { camera_id, state, reason }` | Lifecycle transitions: `Starting`, `Streaming`, `Restarting`, `Stopped` |
| `Error { camera_id, message }` | Camera or process errors |
| `FrameSaved { camera_id, filename, raw_filename, timestamp_unix_ns, width, height, detections }` | A logical frame was finalized (raw sibling, completion time, dimensions, and decoded detections recorded when available) |
| `FramePruned { camera_id, filename }` | A frame was removed by caps or retention while indexing is enabled |
| `FrameRejected { camera_id, reason }` | Label-filter rejection, discarded pending frame, or failed rename finalization |
| `DetectionUpdate { camera_id, detections }` | Cumulative decoded detection count update |
| `StatsUpdate { camera_id, stats }` | Cumulative B2 `CameraStats` snapshot |
| `StatsSummary { camera_id, stats, final_update }` | Periodic or final per-camera stats summary |

The channel uses the standard library's bounded
`std::sync::mpsc::sync_channel`; no async runtime is added. `EventPublisher`
wraps `SyncSender` and exposes only non-blocking `try_send`, returning
`EventSendError::Full` or `EventSendError::Disconnected` instead of waiting. It
keeps atomic counters for published events, full drops, and disconnected drops;
the total drop count is the sum. A full queue or missing consumer therefore
never blocks a camera supervisor or media callback.

`EventConsumer` runs a single standard-library consumer thread over
`EventReceiver`. It polls with a short timeout, applies events in channel order,
and on shutdown drains queued events before joining. The daemon's consumer
updates `MetricsStore`; no per-frame logging is added.

Camera supervisors publish events where they already handle lifecycle changes,
finalized/rejected frames, decoded detections, and stats samples. In plain
counter mode without metadata/filtering/raw framing, there is no per-frame
completion message, so saved-frame totals reach metrics through the periodic
`StatsUpdate`/`StatsSummary` snapshots instead of per-frame `FrameSaved`
events. The stale-consumer path counts dropped events, and periodic summaries
re-establish exact cumulative totals.

### Metrics sampling and B2 compatibility

B2 `StatsTracker` remains the source of truth for `CameraStats`. Periodic log
format, cadence (`supervision.stats_interval_seconds`, default 60), final
stop/restart lines, and `stats_interval_seconds = 0` log suppression are
unchanged.

When metrics are enabled, the supervisor samples stats about once per second
(`METRICS_SAMPLE_INTERVAL`) and publishes snapshots so `/metrics` can reflect
changes between long log intervals. If metrics are enabled while
`stats_interval_seconds = 0`, stats collection hooks (`tensor_filter latency=1`,
sink names, and the detection appsink when the decoder is supported) are active
so metrics have B2 data, but periodic/final stats log lines remain disabled.
When both metrics and logging are disabled, the pipeline is unchanged from B2.

Counters are cumulative since each camera supervisor started and survive
pipeline restarts exactly as in B2; a daemon process restart creates new
supervisors and resets all per-camera counters. Event published/dropped
counters, `metrics_requests_total`, and process uptime/memory start at zero/new
process start. Restarting a pipeline increments `pharus_camera_restarts_total`
and keeps cumulative B2 counters.

### Prometheus endpoint

`src/metrics.rs` implements a minimal dependency-free HTTP server on
`std::net::TcpListener`:

- `GET /metrics` returns `200 OK` with
  `Content-Type: text/plain; version=0.0.4; charset=utf-8` and Prometheus text
  exposition format.
- Unknown routes return `404 Not Found`; methods other than `GET` return
  `405 Method Not Allowed` with `Allow: GET`; malformed request lines return
  `400 Bad Request`; oversized headers return
  `431 Request Header Fields Too Large`.
- The endpoint exposes process health (`pharus_build_info`,
  `pharus_process_start_time_seconds`, `pharus_process_uptime_seconds`,
  optional Linux `pharus_process_resident_memory_bytes`,
  `pharus_process_errors_total`, `pharus_metrics_requests_total`), event channel
  health (`pharus_event_queue_capacity`, `pharus_events_published_total`,
  `pharus_events_dropped_total`, and full/disconnected drop breakdowns), and
  per-camera B2 counters plus `pharus_camera_up`,
  `pharus_camera_restarts_total`, and `pharus_camera_errors_total`.
- Label values are escaped for backslash, double quote, and newline. Camera
  series are emitted in sorted camera-ID order for stable output.
- Optional `pharus_camera_detections_total` and
  `pharus_camera_inference_latency_milliseconds` series are omitted until the
  supervisor has a value (for example when the decoder mode has no Rust
  decoder), avoiding misleading zeros.
- `pharus_camera_dropped_total` uses the B2 definition
  (`detect_dropped + save_dropped + rejected`); saved raw/annotated pairs count
  once; pruning increments `pharus_camera_pruned_total` without reducing saved
  totals. Metrics do not change saved names, sidecars, filters, raw pairing,
  cooldowns, caps, or retention.
- [ADR 0013](0013-api-images-metrics-cursors.md) appends bounded, fixed-label
  API request/lifecycle counters (`pharus_api_*`) to the same `/metrics`
  output. API accounting works even when `metrics.enabled = false`, but only
  the enabled `/metrics` listener exposes it; existing metric names, labels,
  and semantics are unchanged.

The listener thread accepts connections with a short poll interval and spawns a
bounded worker per connection (up to 64 concurrent connections) with short
socket read/write timeouts and a request deadline. A slow or malformed client
can occupy at most its own worker and exits on timeout or shutdown; it cannot
block other requests, camera supervisors, or the event channel. Shutdown sets a
flag checked by the listener and workers, then joins them; workers exit within
their short I/O timeout plus request deadline and the listener exits within one
poll interval.

## Consequences

Positive:

- B3 gives future consumers (SQLite index, MQTT, UI) a typed, ordered,
  bounded, non-blocking event source without adding a media-path callback.
- Backpressure is explicit: drops are counted and exposed instead of blocking or
  growing memory without bound.
- B4 reuses B2 counters in a standard scrapeable format without adding an HTTP
  crate, async runtime, or changes to the media pipeline.
- Metrics are opt-in, loopback-only by default, fail clearly on bind errors, and
  leave existing configurations unchanged at defaults.
- Slow clients, slow consumers, and shutdown are isolated from cameras.

Negative:

- Events are best-effort under backpressure; if the channel fills, per-frame
  `FrameSaved`/`FrameRejected` events can drop. Periodic cumulative
  `StatsUpdate`/`StatsSummary` snapshots correct metrics totals, but an external
  per-frame consumer must handle gaps or size/consume the channel appropriately.
- Plain counter mode without metadata/filtering/raw framing has no per-frame
  saved event; metrics reflect new saves at the sampling interval.
- Counters are in-memory, cumulative per supervisor since process start, and
  reset on daemon restart. There is no durable history or persistence.
- Enabling metrics adds a small ~1 s stats sampling loop and an event consumer
  thread; enabling it with `stats_interval_seconds = 0` also enables the B2
  stats pipeline hooks (while keeping logs off).
- The metrics endpoint is intentionally small: it does not implement TLS,
  authentication, keep-alive, or full HTTP parsing. Keep the default loopback
  bind unless a trusted network/proxy fronts it.

## Alternatives Considered

### Tokio and an async event/channel stack

Rejected: the daemon has no async runtime and the workload is a handful of
standard camera threads. `std::sync::mpsc::sync_channel` provides bounded
`try_send` and explicit disconnect behavior without new dependencies or
executors. It is also easy to unit-test deterministically.

### Unbounded event channel

Rejected: a slow or disconnected consumer could grow memory without bound.
The bounded channel with explicit `Full`/`Disconnected` drop accounting keeps
memory bounded and makes backpressure observable.

### Camera threads updating shared metrics under a lock directly

Rejected for the primary status path: even a short lock could couple camera
supervision to a stalled reader, and it bypasses B3. Camera threads only call
non-blocking `try_send`; the consumer owns state updates under a short RwLock.
The metrics endpoint copies a snapshot under the read lock and formats outside
it, so network requests never hold locks while writing to clients.

### An HTTP crate or async web framework

Rejected for a single small endpoint. A few dozen lines over `TcpListener` with
socket timeouts, bounded workers, and strict request-size limits cover the
Prometheus scrape case without adding a dependency tree or async runtime.

### Binding all interfaces by default

Rejected: an observability endpoint should not expose camera names/counters on
public interfaces without explicit configuration. The default is loopback, and
binding another address is a deliberate config choice.

## Follow-up

- Done: config defaults/validation, typed event model, bounded try_send channel
  with drop accounting, ordered consumer shutdown, Prometheus formatting and
  escaping, endpoint route/method/error handling, slow-client isolation, bind
  failure fail-fast, and shell-level daemon lifecycle coverage.
- Done: the E1 SQLite index consumes `FrameSaved`/`FramePruned` events through
  the bounded event stream into a separate bounded writer queue and thread
  ([ADR 0011](0011-sqlite-index.md)); its default is off and existing event
  drop/ordering semantics are unchanged.
- Done: [ADR 0013](0013-api-images-metrics-cursors.md) exposes API
  request/route/status, active-connection, rejection, query-error, and query
  duration metrics through this endpoint without changing existing series.
- Future consumers (E2 MQTT) can subscribe to the same
  `EventPublisher`/`EventReceiver` path; no media pipeline change is required.
- Add new B2 fields to both `CameraStats::format_log` and
  `format_prometheus` when statistics expand, and keep optional series omitted
  until available.
- Keep metrics opt-in and loopback-default; document any future TLS/auth or
  public bind guidance separately.
