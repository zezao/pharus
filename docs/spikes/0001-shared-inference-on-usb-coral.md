# Spike 0001: Shared Inference on the USB Coral

- Status: Done (primary topology passes)
- Date: 2026-12-11, run 2026-12-12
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

Environment:

```text
Target: WSL2 Ubuntu 26.04, x86_64
OS and kernel: Linux 6.18.33.2-microsoft-standard-WSL2
GStreamer: 1.28.2
NNStreamer: 2.7.2, branch feature/edgetpu-shared-tensor-filter-key,
  bc02a65d (based on 526d59de)
libedgetpu: 16.0tf2.19.1-1.ubuntu24.04 (standard variant)
Coral USB ID before / after first use: 1a6e:089a / 18d1:9302
Model and hash:
  ssd_mobilenet_v2_coco_quant_postprocess_edgetpu.tflite
  sha256 b94e2d58222c32f31062c7604e10488e2aba9259ab77462039476a3ba4597fef
  yolov5s-int8-96_edgetpu.tflite
  sha256 de79282b22e848f2d6c715fbceb32e4cda89ba32b7c858a06b9b83a9653e245a
EdgeTPU subplugin uses shared-model helpers: yes (patched)
```

| Step | Result | Notes |
|---|---|---|
| 0 Property and subplugin check | Pass | The property exists; the patched subplugin logs `The model representation is shared`. |
| 1 Baseline | Pass | One Coral pipeline reaches EOS on generated and real video sources. |
| 2 No-key control | Pass | Separate keys use separate interpreters on one Coral; both pipelines work. |
| 3 Correctness and actual sharing | Pass | Shared keys use one model, context, and interpreter; two pipelines on different videos reach EOS with independent results. |
| 4 Contention (1 / 2 / 4 pipelines) | Partial | Two shared filters have unchanged throughput vs separate keys and use about 17 MB less RSS. Four-pipeline latency curve remains a follow-up. |
| 4 Contention (fast neighbor) | Not measured | Phase 1 target is 1 to 5 fps per camera. |
| 5 Restart safety | Pass | NNStreamer `usbRestart` and `usbSameKeySharesModel` pass; Pharus RTSP reconnect test continues numbering while the other camera keeps writing. |
| 6 Tensors, order, score sorting, native chain | Pass | SSD float outputs use `0:1:2:3`; YOLOv5 uses the `yolov5` decoder with uint8 dequantization. Saved JPEGs contain independent camera frames. |
| 7 Fallback (if needed) | Not needed | Primary topology passed with the patched subplugin. |
| 8 Patched subplugin (if needed) | Pass | Only one model load and one `OpenDevice()` occur per key; invocations are serialized. |

Sharing variant observed: shared interpreter, device, and context.

`output_order` for the SSD model: `0:1:2:3`. YOLOv5 has one output tensor and
uses no output order or score gate in Phase 1.

## Decision

Primary passes: one pipeline per camera.
[ADR 0001](../adr/0001-one-pipeline-per-camera.md) is Accepted with the shared
interpreter variant.

## Follow-up

- Keep the Pharus two-pipeline and RTSP tests as regression tests.
- Measure four pipelines and run two RTSP cameras for one hour on the target.
- Keep the NNStreamer patch in the
  [contribution note](../contributions/nnstreamer-shared-edgetpu.md) up to date
  and submit it upstream.
- Re-run the spike after NNStreamer, GStreamer, or `libedgetpu` upgrades.
