# ADR 0001: One Pipeline per Camera with a Shared Detector

- Status: **Accepted** for Phase 1, after [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md)
- Date: 2026-12-11, accepted 2026-12-12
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
`tensor_filter` has a `shared-tensor-filter-key` property intended to share a
model representation between filter elements. Then every camera can have its
own pipeline, and no routing is needed at all.

That sharing is not automatic. The property exists in
`tensor_filter_common.c`, but a subplugin must call the shared-model helpers to
use it. In the current NNStreamer tree, the TensorFlow Lite subplugin does
(`tensor_filter_tensorflow_lite.cc`), while the EdgeTPU subplugin does not:
`tensor_filter_edgetpu.cc` opens the device and builds its own interpreter
without referencing the shared-model API.

This leaves two separate questions:

1. Can multiple EdgeTPU `tensor_filter` elements in one process safely share
   the device/context?
2. Does a model interpreter actually get shared, or does each pipeline load
   its own copy?

The primary topology only needs (1) for correctness. It needs (2) for the
resource and model-loading claims.

## Decision

Use one `gst::Pipeline` per camera. All cameras run in one process. Each
camera's pipeline contains its own `tensor_filter`, so a result cannot leave
the pipeline that produced it. The intended resource-sharing mechanism is
`shared-tensor-filter-key`.

This decision is conditional. It becomes Accepted only if Spike 0001 shows
that, on the USB Coral:

- several pipelines can use the device at the same time;
- results stay correct in each pipeline;
- stopping and rebuilding one pipeline does not disturb the others;
- latency under contention is acceptable.

The spike must also record which sharing variant is real:

- **shared interpreter:** the EdgeTPU subplugin uses the key and all filters
  share one model representation;
- **shared device/context, separate interpreters:** each pipeline loads its
  own model, but they share the EdgeTPU context/device;
- **no sharing:** the second pipeline cannot use the device.

Accepting the primary topology with separate interpreters is allowed if
latency, memory, and restart behavior are acceptable. The ADR must then stop
claiming one shared model instance.

The current EdgeTPU subplugin does not appear to implement the shared-model
path, so the spike must check actual model-loading behavior rather than only
checking that the property exists.

If the device itself cannot be shared, the preferred next step is to patch the
NNStreamer EdgeTPU subplugin so `shared-tensor-filter-key` owns one context and
one interpreter with serialized invocation. This is a generic upstream
contribution; the plan is in
[the NNStreamer shared EdgeTPU contribution note](../contributions/nnstreamer-shared-edgetpu.md).
The D5b single-pipeline fallback remains the fallback if the patch is not
available for the target.

### Results

Spike 0001 ran on 2026-12-12 with the patched EdgeTPU subplugin
(commit `bc02a65d`, based on NNStreamer `526d59de`) on the USB Coral.

- Two independent pipelines with the same key share one loaded model, one
  device context, and one interpreter. The subplugin logs
  `The model representation is shared` for the second instance.
- Throughput was unchanged compared with two separate keys on one Coral, and
  the shared configuration used about 17 MB less RSS.
- Shared invocations are serialized by the subplugin's invoke lock. At the
  Phase 1 rate of 1 to 5 fps per camera, the added wait is acceptable.
- Two Pharus pipelines on different videos reached EOS with independent
  results. Restarting one pipeline did not disturb the other, and the
  NNStreamer restart and concurrent-invoke tests pass.
- The two-output cases in the tests are the SSD postprocess model
  (`output_order = 0:1:2:3`, float32 outputs) and YOLOv5 (`yolov5` decoder,
  uint8 output dequantized with `typecast:float32,add:-3,mul:0.00988373`).
- Four pipelines at 5 fps each inferred 100% of their expected frames over a
  120 s run. The combined median was 18.4 ms, the p95 was 35.7 ms, and RSS was
  207.8 MiB. The 4-pipeline p95 is well under the 100 ms budget in the spike.
- The CPU comparison on the same harness kept 100% of 5 fps at one and two
  pipelines (medians 78.7 and 92.1 ms) but fell to about 62.5% at four
  pipelines (median 318.3 ms). The CPU backend is therefore for development and
  low-rate use, not a replacement for the Coral at four 5 fps cameras.
- Two RTSP cameras then ran through the Pharus daemon for 3602 s on the USB
  Coral at 2 fps each. cam0 saved 7195 frames and cam1 saved 7183 (about
  1.99 fps each). Process RSS stayed at 171.3 to 171.5 MiB and CPU at 19.6% to
  21.2%. There were no restarts or errors; both pipelines stopped cleanly on
  SIGINT. The log is summarized in
  [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md#sustained-two-camera-run-2026-12-12).
- Four RTSP cameras then ran through the Pharus daemon for 3604 s on the USB
  Coral at 2 fps each. The four cameras saved 7196, 7184, 7198, and 7198 frames
  (about 1.99 fps each). Process RSS stayed at 327.9 to 351.8 MiB with no
  upward trend and CPU averaged 41.7%. There were no restarts, errors, or
  dropped events; all four pipelines stopped cleanly on SIGINT. The run used
  `config/pharus.coral-rtsp-soak4.example.toml` and `scripts/soak-sample`, and
  is summarized in
  [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md#sustained-four-camera-run-2026-12-17).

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

- Each camera branch needs a stable stream-id. The current idea is to stamp it
  with the camera ID before the `funnel`, but rewriting or injecting a sticky
  `STREAM_START` from a pad probe needs a proof of concept. If that is awkward,
  use the camera's actual stream-id and map it to the tail instead.
- The demux side picks the camera from `pad.stream_id()`. A map from stream-id
  to tail is built before data flows, and an unknown stream-id is an error that
  is logged and dropped.
- The tail is exactly the per-camera tail of the primary topology, so the
  config, output format, and template mostly carry over.
- Stock `streamiddemux` does not release one src pad on its own; it removes
  src pads when the pipeline goes to READY. The fallback must therefore either
  keep a camera's tail alive across reconnects and reuse the existing demux pad,
  or reset/rebuild the shared pipeline. Resetting the shared pipeline disturbs
  every camera, so tail reuse is the preferred design and needs a test.
- Reconnecting a camera means unlinking its branch, releasing its `funnel`
  request pad, and reusing or rebuilding its tail. This needs tests for add and
  remove while PLAYING, including the case where the removed camera is the one
  the `funnel` is currently forwarding, and the case where the source stream-id
  changes.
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

- The shared interpreter depends on the patched EdgeTPU subplugin until the
  NNStreamer change is merged and packaged. Without the patch each pipeline
  loads its own model, so memory use and model-load time grow with the camera
  count. The device/context path still works.
- Multiple pipelines use the device/context concurrently; Spike 0001 verified
  this with one, two, and four pipelines.
- Cameras contend through the shared interpreter's lock, so scheduling is not
  strictly fair. Spike 0001 measured 100% frame delivery at four pipelines and
  5 fps each, which is enough for Phase 1.
- All cameras share one process. A crash inside a library takes all of them
  down. The single-pipeline design has the same weakness.
- The pipelines share the system clock but not a pipeline clock or base time.
  Nothing in Phase 1 compares timestamps across cameras.

## Alternatives Considered

### One pipeline with custom `roundrobin` and `streamrouter` plugins

Rejected for Phase 1. See the context. Moved to the roadmap as a standalone
side project.

### One pipeline with stock `funnel` and `streamiddemux`

Kept as the fallback. The Python POC proves the core mechanism, but the
fallback adds dynamic pad handling, stream-id stabilization, and a
`streamiddemux` reconnect design. It is not simply the POC with one bug fixed.

### A separate process per camera

Rejected. The Coral can be opened by one process at a time, and separate
processes cannot share a model instance. A detector service that other
processes call would work, but it adds a network or shared-memory layer that
Phase 1 does not need.

### Keep the Python POC and bind the camera in each callback

The smallest fix for the bug. Rejected because the project goals include Rust
and a clean architecture, not just fixing the bug.

## Follow-up

- Done: the patched EdgeTPU subplugin implements the shared-model lifecycle,
  and Spike 0001 confirmed a shared interpreter on the USB Coral.
- Done: Pharus has one-pipeline-per-camera tests with two CPU and two Coral
  pipelines, RTSP loopback tests on real videos, and a reconnect test.
- Done: measured the four-pipeline latency curve and ran two RTSP cameras for
  one hour without a crash as the final hardware validation.
- Submit the EdgeTPU shared-model patch upstream; keep the local commit and
  build instructions in the
  [contribution note](../contributions/nnstreamer-shared-edgetpu.md) until it
  is merged.
- Re-run the spike after NNStreamer, GStreamer, or `libedgetpu` upgrades.
