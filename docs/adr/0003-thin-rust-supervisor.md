# ADR 0003: A Thin Rust Supervisor

- Status: Accepted
- Date: 2026-12-11
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)

## Context

With native components ([ADR 0002](0002-native-nnstreamer-components.md)), the
pipeline does all the media work. Something still has to:

- read and validate the config;
- build one pipeline per camera from a template;
- link the decoder's video pad, which only exists after the stream is probed;
- create output directories and choose the first file number;
- restart a camera that fails, stalls, or reaches the end of a file;
- host all pipelines in **one process**, because a shared Coral
  device/context ([ADR 0001](0001-one-pipeline-per-camera.md)) cannot be
  shared between processes.

GStreamer streaming threads must not be blocked by disk I/O, locks, or other
slow work. A frame-rate callback that blocks causes dropped frames and stalls.

## Decision

Rust is a thin supervisor around the pipelines. It does the list above and
nothing else.

### Rules

- Rust never maps buffers, reads tensors, or encodes images.
- In the primary topology, the only callback is the `pad-added` closure that
  links a camera's video pad. It links pads and returns. No callback touches the
  disk, takes long locks, or blocks.
- The fallback topology needs additional stream-id mapping and reconnect logic.
  That exception must be designed and tested separately; it does not change the
  “no blocking media callbacks” rule.
- Each camera has one supervisor thread (standard library threads). It owns its
  pipeline, waits on its bus, and runs the restart loop. Phase 1 has no async
  runtime and no event channel.
- A pipeline is fully built before it is set to PLAYING. Closures capture their
  own camera's elements. No callback reads a "current camera".
- Disk work happens only when a pipeline is built (create the directory, scan
  for the next file number), never during streaming.
- Stall detection reads `videorate`'s `in` counter every few seconds. This is a
  property read, not a callback.
- Per-camera statistics sample native `videorate`, queue, `tensor_filter`, and
  `multifilesink` properties from the supervisor thread and add supervisor
  event counts; no streaming callback is added ([ADR 0009](0009-camera-statistics.md)).
- Logging goes through `tracing` or `log`. Phase 1 has no structured events.
- Startup failures that retrying cannot fix (for example the detector cannot be
  opened) exit with a non-zero status and a clear message.

### Size

The expected size is a few hundred lines in four modules: `main`, `config`,
`pipeline`, `camera`. That is a guess, not a limit. If the code grows well past
it, check whether work has crept in that a native element could do.

## Consequences

Positive:

- Small, readable code with an obvious structure.
- No risk of blocking the media path from Rust code.
- Easy to unit-test: config validation, template rendering, start-index logic,
  and backoff are all pure functions.
- Later layers (events, API, database) can be added around the supervisor
  without changing the pipelines.

Negative:

- Without events or metrics, observing a running system means reading logs.
- Standard threads do not scale to many API or database tasks. That is a
  problem for the roadmap's application layer, not for Phase 1.

## Alternatives Considered

### `gst-launch-1.0` and systemd, no Rust

The least code. Rejected because separate processes cannot share a detector
instance, and there is no reconnect or stall handling.

### Async runtime (Tokio) and a typed event channel from the start

Rejected for Phase 1 because there is no consumer for events. The design is
recorded in the roadmap (B3): bounded channel, non-blocking `try_send` from
callbacks, drops counted instead of blocking.

### GLib main loop

Not needed. Each supervisor thread polls its own bus with a timeout. If a later
element requires a main loop, run one on a dedicated thread; the rules above do
not change.

### Separate processes for media and control

Deferred. It adds IPC and deployment work that Phase 1 does not need.

## Follow-up

- Keep the callback rule as a code-review item.
- Revisit when the first roadmap item that needs structured data is picked up.
