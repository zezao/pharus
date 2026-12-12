# Spike 0001: Shared Inference on the USB Coral

- Status: Planned
- Date: 2026-12-11
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)
- Related ADRs: [ADR 0001](../adr/0001-one-pipeline-per-camera.md),
  [ADR 0004](../adr/0004-detector-backends-and-hardware.md)
- Decides: one pipeline per camera (D5) or the single-pipeline fallback (D5b)

## Question

Can two or more GStreamer pipelines in one process share a single detector on
the USB Coral through NNStreamer's `shared-tensor-filter-key`, with correct
results, acceptable latency, and safe restarts?

The spike also reads the model's real output tensors, to confirm the settings
that the native detection chain depends on (`output_order`, the score position
used by `tensor_if`).

## Environment to record

- target architecture, OS, and kernel;
- GStreamer version;
- NNStreamer version or commit;
- `libedgetpu` version and variant (standard or maximum);
- Coral device (USB), and its USB ID before and after first use;
- model file and its hash;
- whether `gst-inspect-1.0 tensor_filter` lists a `shared-tensor-filter-key`
  property;
- whether the target's EdgeTPU subplugin actually calls the shared-model
  helpers, or logs that a model representation is shared.

The spike runs on the target. A CPU-backend run on a laptop is useful for
rehearsal, but does not count.

The property check alone is not enough. In the current NNStreamer tree,
`shared-tensor-filter-key` is defined in `tensor_filter_common.c` for every
subplugin, but the EdgeTPU subplugin
(`tensor_filter_edgetpu.cc`) builds its own interpreter and does not reference
the shared-model API. The TensorFlow Lite subplugin does use it. The spike must
distinguish a shared interpreter from separate interpreters sharing a device.

## Procedure

Use a throwaway Rust binary under `spikes/shared-detector/` that builds the
pipelines with `gstreamer-rs`. Shell scripts with `gst-launch-1.0` are enough
for steps 0, 1, and 6. Steps 2 onward need several pipelines in one process, so
they require the Rust binary.

### 0. Property and subplugin check

Run `gst-inspect-1.0 tensor_filter` and look for `shared-tensor-filter-key`.
Also inspect the target's EdgeTPU subplugin source, if available, or its debug
logs:

```text
grep -R "shared_tensor_filter_key" <nnstreamer-source>/ext/nnstreamer/tensor_filter/tensor_filter_edgetpu.cc
```

If the property exists but the subplugin ignores it, the spike can still
continue; it will test the “separate interpreters, shared device” variant.
Record the result explicitly. If the property does not exist, skip to the
fallback check (step 7).

### 1. Baseline

One pipeline:

```
filesrc/imagefreeze (still image) ! decodebin ! videoconvert ! videoscale
  ! video/x-raw,width=300,height=300,format=RGB
  ! tensor_converter
  ! tensor_filter framework=edgetpu model=<model> custom=device_type:usb
  ! fakesink
```

Confirm the Coral opens, and record per-frame inference time and the achievable
frame rate.

### 2. No-key control

Two pipelines in one process, same model, **no** shared key. Record what
actually happens.

- If the second pipeline fails or reports the device busy, device access is
  exclusive and the shared-key or fallback path matters.
- If both pipelines work, multiple interpreters already coexist. That is a
  valid outcome: the primary topology can work without model sharing, but it
  loads the model twice. Measure memory, load time, and contention.
- Do not treat “second pipeline works” as a failure. It only means the
  `shared-tensor-filter-key` is not required for device access.

### 3. Shared key, correctness and actual sharing

Two pipelines, same shared key, same model. Feed one a still image with a
person and the other a still image with a car, looped at 5 fps for 5 minutes.
Attach the native decoder chain (or print the output tensors) to each.

Pass:

- each pipeline reports detections that match its own image only;
- no crashes, and no cross-pipeline results;
- the spike records whether the model is actually shared:
  - look for the subplugin's “model representation is shared” log line;
  - compare model-load counts and process RSS before and after the second
    pipeline;
  - inspect the target's EdgeTPU subplugin if logs are inconclusive.

If the key is ignored, record “device/context shared, interpreters separate”
and continue. Correctness is the hard requirement; model sharing is a resource
optimization.

### 4. Contention

Run 1, 2, and 4 pipelines at 5 fps each. Then run one pipeline at the maximum
rate next to one at 5 fps. Record per-pipeline inference time (median and 95th
percentile), process RSS, and the share of frames the 5 fps pipeline gets
inferred. Record whether the run used a shared interpreter or separate
interpreters.

### 5. Restart safety

With pipeline A running, stop and rebuild pipeline B 50 times. Then swap the
roles. Check:

- A keeps producing correct detections;
- no deadlock, crash, or growing memory;
- B's first result after each restart is correct;
- model/link reference counts and RSS return to a stable baseline.

### 6. Output tensors and the native chain

On a single pipeline with a real photo that has several objects:

- print the number, type, and dimensions of the output tensors;
- confirm which index holds locations, classes, scores, and count, and set
  `output_order` accordingly (`0:1:2:3` or `3:2:1:0`);
- confirm that the scores are sorted from highest to lowest (the `tensor_if`
  gate looks only at the first);
- run the native chain of RFC section 5 (`tensor_decoder`, `compositor`,
  `tensor_mux`, `tensor_if`, `jpegenc`, `multifilesink`) with the option
  strings rendered from config, and check that the saved JPEG has the right
  boxes.

### 7. Fallback check (only if step 0, 3, or 5 fails)

One pipeline with two camera branches into a `funnel`, then the shared chain
and a `streamiddemux`. First prove the stream-id mechanism:

- verify that a pad probe or small element can inject or preserve a stable
  `STREAM_START` for each camera branch;
- if event rewriting is awkward, use the camera's actual stream-id and map it
  to the tail instead; record which approach works.

Then run 1,000 interleaved frames from two different images and check:

- each demuxed pad's stream-id matches the intended camera ID or mapping;
- each detection lands on the pad of the camera that sent the image;
- the camera's tail gets only its own frames.

Finally, test reconnects:

- stop and rebuild one camera branch while the other keeps running;
- reuse the existing demux pad and tail, or reset the shared pipeline;
- verify that `streamiddemux` does not retain a stale pad/tail link and that
  the reconnected camera resumes on the correct tail;
- test both the same-stream-id and changed-stream-id reconnect cases.

### 8. Patched-subplugin check (only if the patch is available)

If the primary topology failed because independent EdgeTPU filters cannot
share the device, build NNStreamer with the shared-model EdgeTPU patch described
in [the contribution note](../contributions/nnstreamer-shared-edgetpu.md), then
repeat steps 2, 3, 4, and 5 with the patched subplugin.

Pass:

- only one model load and one `OpenDevice()` occur;
- concurrent invocations return correct, non-crossed results;
- pipeline stop/restart releases and reacquires the shared model safely;
- latency and memory are acceptable.

Record the patch commit/version.

## Pass criteria (primary topology)

- Steps 3, 5, and 6 pass.
- The sharing variant is recorded: shared interpreter, shared device/context
  with separate interpreters, or no sharing.
- Step 4: the 95th percentile of inference time with 4 pipelines at 5 fps is
  under 100 ms, and a fast neighbor does not starve a 5 fps pipeline (at least
  90% of its frames are inferred).

## Fail criteria

- A second pipeline cannot use the device, results cross between pipelines,
  restarts deadlock or crash, memory grows without bound, or latency is over
  the budget. Then try the patched subplugin (step 8), or use the fallback
  confirmed by step 7.
- Model sharing being absent is not by itself a failure. It changes the
  resource picture and the ADR wording.
- If the primary, the patched subplugin, and the fallback all fail, stop and
  revisit the design. The last resort (Rust-side inference through TFLite
  bindings) is in the roadmap (G4).

Step 6 must pass in every topology that uses the native chain. A failure there
means fixing the option strings or the model setup, not changing the topology.

## Results

Fill in after running on the target.

Environment:

```text
Target:
OS and kernel:
GStreamer:
NNStreamer:
libedgetpu:
Coral USB ID before / after first use:
Model and hash:
EdgeTPU subplugin uses shared-model helpers: yes / no / unknown
```

| Step | Result | Notes |
|---|---|---|
| 0 Property and subplugin check | | |
| 1 Baseline | | |
| 2 No-key control | | |
| 3 Correctness and actual sharing | | |
| 4 Contention (1 / 2 / 4 pipelines) | | |
| 4 Contention (fast neighbor) | | |
| 5 Restart safety | | |
| 6 Tensors, order, score sorting, native chain | | |
| 7 Fallback (if needed) | | |
| 8 Patched subplugin (if needed) | | |

Sharing variant observed: shared interpreter / shared device with separate
interpreters / no sharing.

`output_order` for the chosen model: `____`

## Decision

- Primary passes: one pipeline per camera. Update
  [ADR 0001](../adr/0001-one-pipeline-per-camera.md) to Accepted with the
  sharing variant and measurements.
- Primary fails but the patched subplugin (step 8) passes: one pipeline per
  camera with the upstream shared-model EdgeTPU patch. Update ADR 0001 and the
  [contribution note](../contributions/nnstreamer-shared-edgetpu.md).
- Primary and patch fail, but fallback step 7 passes: the single-pipeline
  fallback. Update ADR 0001 the same way, and add tests for adding and removing
  cameras while PLAYING and for demux-pad reuse.
- All fail: stop and revisit the design before writing the supervisor.

## Follow-up

- Keep the spike code as a regression test.
- If step 8 is needed, keep the NNStreamer patch in the
  [contribution note](../contributions/nnstreamer-shared-edgetpu.md) up to date
  and submit it upstream.
- Re-run it after NNStreamer, GStreamer, or `libedgetpu` upgrades.
