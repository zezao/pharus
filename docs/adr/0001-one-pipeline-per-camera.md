# ADR 0001: One Pipeline per Camera with a Shared Detector

- Status: **Proposed**, pending [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md)
- Date: 2026-12-11
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)

## Context

Several cameras must share one detector, because the Coral is a single
device and only one owner can use it at a time. After inference, each result
must reach the camera that produced the frame.

The Python POC used one pipeline for everything: a stock `funnel` merged the
cameras, one shared chain ran the detector, and a stock `streamiddemux` split
the results again by stream-id. The routing itself works. The bug was in
camera association: asynchronous callbacks read a single mutable `self.cam`,
so a late callback could attach a result to the wrong camera.

An earlier draft of this project kept one pipeline and replaced `funnel` and
`streamiddemux` with two custom Rust plugins. That is the riskiest code in the
project, and it solves fairness, which a few cameras at a few frames per second
do not need.

There is a simpler idea. If all pipelines live in one process, NNStreamer's
`tensor_filter` can share a single model instance between pipelines through
the `shared-tensor-filter-key` property. Then every camera can have its own
pipeline, and no routing is needed at all.

## Decision

Use one `gst::Pipeline` per camera. All cameras run in one process, and their
`tensor_filter` elements share one detector through the same
`shared-tensor-filter-key`.

This decision is conditional. It becomes Accepted only if Spike 0001 shows
that, on the USB Coral:

- the property exists and works with the `edgetpu` subplugin;
- results stay correct when several pipelines share the detector;
- stopping and rebuilding one pipeline does not disturb the others;
- latency under contention is acceptable.

### Ownership rules

- Each camera thread owns its pipeline and nothing else owns it.
- A pipeline is fully built before it is set to PLAYING.
- Every callback is a closure that captures its own camera's elements. No
  callback reads a global "current camera".
- Reconnecting a camera means setting its pipeline to NULL, dropping it, and
  building a new one from the same template.

### Fallback (if the spike fails)

Use one pipeline for all cameras, with stock elements:

```
camera branch cam0 ─┐
camera branch cam1 ─┼─► funnel ─► preprocess ─► tensor_filter ─► queue ─► streamiddemux
camera branch cam2 ─┘                                                       │
        each demuxed pad ─► that camera's tail (decoder, compositor, mux, gate, JPEG, file)
```

- Each camera branch stamps its stream-id with the camera ID, using a pad probe
  on its last pad before the `funnel`. The stream-id is a fixed string, not
  something discovered later.
- The demux side picks the camera from `pad.stream_id()`. A map from camera ID
  to tail is built before data flows, and an unknown stream-id is an error that
  is logged and dropped.
- The tail is exactly the per-camera tail of the primary topology, so the
  config, output format, and template mostly carry over.
- Reconnecting a camera means unlinking its branch, releasing its `funnel`
  request pad, and building a new branch. This needs tests for add and remove
  while PLAYING, including the case where the removed camera is the one the
  `funnel` is currently forwarding.
- Evidence that stream-ids survive the inference path: the POC's
  `streamiddemux` depends on it. The spike checks it again on the target.

## Consequences

Positive (primary topology):

- Routing does not exist, so wrong-camera attribution is impossible by
  construction.
- Failure isolation is real: each camera has its own pipeline, bus, and
  lifecycle.
- No custom GStreamer plugins and no dynamic pad management on a shared
  pipeline.
- Adding or removing a camera later is starting or stopping a thread (see the
  roadmap).
- The Rust code is simple: a loop that builds and supervises one pipeline.

Negative:

- Depends on `shared-tensor-filter-key` working with the Coral. This is
  unverified.
- Cameras contend for the detector through a lock inside the shared instance, so
  scheduling is not strictly fair. At these rates this should not matter, and
  the spike measures it.
- All cameras share one process. A crash inside a library takes all of them
  down. The single-pipeline design has the same weakness.
- The pipelines share the system clock but not a pipeline clock or base time.
  Nothing in Phase 1 compares timestamps across cameras.

## Alternatives Considered

### One pipeline with custom `roundrobin` and `streamrouter` plugins

Rejected for Phase 1. See the context. Moved to the roadmap as a standalone
side project.

### One pipeline with stock `funnel` and `streamiddemux`

Kept as the fallback. Technically sound, and the Python POC proves the
mechanism. It costs dynamic pad handling when cameras reconnect.

### A separate process per camera

Rejected. The Coral can be opened by one process at a time, and separate
processes cannot share a model instance. A detector service that other
processes call would work, but it adds a network or shared-memory layer that
Phase 1 does not need.

### Keep the Python POC and bind the camera in each callback

The smallest fix for the bug. Rejected because the project goals include Rust
and a clean architecture, not just fixing the bug.

## Follow-up

- Run Spike 0001, then update this ADR to Accepted (primary) or Accepted
  (fallback), with the measurements.
- If the fallback is chosen, add tests for add and remove while PLAYING.
- Re-run the spike after NNStreamer, GStreamer, or `libedgetpu` upgrades.
