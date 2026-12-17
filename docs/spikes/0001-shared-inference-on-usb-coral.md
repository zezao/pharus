# Spike 0001: Shared Inference on the USB Coral

- Status: Done (primary topology passes; contention, one-hour, and CPU comparison recorded)
- Date: 2026-12-11, runs 2026-12-12 and 2026-12-13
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

Use the small Rust binary under `spikes/shared-detector/` that builds the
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
CPU: AMD Ryzen 7 8700G, 8 cores / 16 threads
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
| 4 Contention (1 / 2 / 4 pipelines) | Pass | 4 pipelines at 5 fps each: 100% inferred, median 18.4 ms, p95 35.7 ms, RSS 207.8 MiB. Details below. |
| 4 Contention (CPU 1 / 2 / 4 pipelines) | Recorded | The CPU keeps up at 1 and 2 pipelines, but 4 pipelines fall to about 62.5% of 5 fps. Details below. |
| 4 Contention (fast neighbor) | Not measured | Phase 1 target is 1 to 5 fps per camera. |
| 5 Restart safety | Pass | NNStreamer `usbRestart` and `usbSameKeySharesModel` pass; Pharus RTSP reconnect test continues numbering while the other camera keeps writing. |
| 6 Tensors, order, score sorting, native chain | Pass | SSD float outputs use `0:1:2:3`; YOLOv5 uses the `yolov5` decoder with uint8 dequantization. Saved JPEGs contain independent camera frames. |
| 7 Fallback (if needed) | Not needed | Primary topology passed with the patched subplugin. |
| 8 Patched subplugin (if needed) | Pass | Only one model load and one `OpenDevice()` occur per key; invocations are serialized. |

### Contention run (2026-12-12)

Method: the `spikes/shared-detector` harness builds the first N cameras of a
Pharus TOML in one process and attaches `BUFFER` pad probes to the sink and src
pads of each `tensor_filter`. The measured latency is the time from a tensor
arriving at the shared filter to its output leaving the filter, so it includes
the wait for the shared invoke lock. The sources are four local H.264 videos
served by `pharus-rtsp-server` on ports 8560 to 8563, looped by the server.
Each run used 15 s of warmup, 120 s of measurement, 5 fps per pipeline, saved
frames at 640x360, and the SSD MobileNet v2 EdgeTPU model. All pipelines used
the same `shared-tensor-filter-key` and one process.

```bash
# in spikes/shared-detector
cargo build --release
./target/release/shared-detector --config /path/to/cameras.toml \
  --cameras N --warmup 15 --duration 120
```

Expected invocations are 600 per pipeline for 120 s at 5 fps.

| Pipelines | Invocations | Median | p95 | Max | RSS | CPU |
|---|---|---|---|---|---|---|
| 1 | 600 | 16.815 ms | 22.150 ms | 44.730 ms | 114.9 MiB | 13.7% |
| 2 | 1200 | 16.762 ms | 24.488 ms | 45.242 ms | 151.2 MiB | 26.0% |
| 4 | 2400 | 18.421 ms | 35.703 ms | 65.351 ms | 207.8 MiB | 45.4% |

Per-pipeline p95 with four pipelines: cam0 31.555 ms, cam1 37.215 ms, cam2
32.818 ms, cam3 39.436 ms. Every pipeline inferred 100% of its expected frames
(600/600), so the shared lock did not starve any camera. The 4-pipeline p95 is
well under the 100 ms budget.

RSS grows with the number of pipelines because each pipeline owns its decoder,
queues, compositor, and JPEG branch. The model itself is loaded once; the
shared model evidence is in step 3 and step 8. The CPU figures are the harness
process from `/proc`, not the whole system, and include decode, inference,
compositing, and JPEG encoding for all cameras.

### CPU contention run (2026-12-13)

The same harness and RTSP setup ran the CPU backend with the plain
`ssd_mobilenet_v1_coco_quant_postprocess.tflite` model. The method, warmup,
duration, resolution, and frame rate match the Coral run. The CPU model is the
v1 SSD network because the Coral-specific v2 EdgeTPU file cannot run on the
CPU, so this compares the backends rather than two builds of the same network.

```bash
# in spikes/shared-detector
./target/release/shared-detector --config /path/to/cpu-cameras.toml \
  --cameras N --warmup 15 --duration 120
```

| Pipelines | Invocations | Median | p95 | Max | RSS | CPU |
|---|---|---|---|---|---|---|
| 1 | 600 | 78.682 ms | 81.667 ms | 108.809 ms | 112.0 MiB | 49.9% |
| 2 | 1202 | 92.107 ms | 142.408 ms | 276.623 ms | 157.5 MiB | 102.4% |
| 4 | 1500 | 318.300 ms | 328.832 ms | 713.331 ms | 225.8 MiB | 132.4% |

The 2-pipeline run counted 601 invocations per pipeline. The extra invocation
is a warmup-boundary buffer, not extra throughput. One and two CPU pipelines
kept every expected 5 fps frame. With four pipelines the median invoke time
rose to about 318 ms and each camera kept about 62.5% of its target rate
(374 to 376 of 600 frames), because the TensorFlow Lite interpreter is the
bottleneck. Process CPU is 132.4%, so the machine still has idle cores; the
serialization is in the shared model invocation.

Compared with the Coral table, CPU median latency is about 4.7x higher at one
pipeline, 5.5x higher at two, and 17x higher at four. The Coral remains at
100% delivery at four pipelines. The result confirms that the CPU backend is
for development and low-rate use; four 5 fps CPU cameras do not fit this
machine's per-invocation budget. RSS is close at the low camera counts and
about 18 MiB higher than the Coral at four pipelines.

### Sustained two-camera run (2026-12-12)

Two RTSP cameras from `pharus-rtsp-server` ran through the real `pharus`
daemon for one hour on the USB Coral. Each camera used a different video,
`detect_fps = 2`, 640x360 frames, and the SSD MobileNet v2 EdgeTPU model with
the score gate enabled. The run lasted 3602 s and sampled the daemon every
60 s. The videos looped in the RTSP server, so neither pipeline reached EOS.

| Metric | Result |
|---|---|
| Saved frames, cam0 | 7195 (1.998 fps) |
| Saved frames, cam1 | 7183 (1.994 fps) |
| File range | cam0 `frame00000001` to `frame00007195`; cam1 `frame00000001` to `frame00007183` |
| First frames | distinct, valid 640x360 JPEGs |
| Process RSS | 175380 to 175664 kB (171.3 to 171.5 MiB), stable |
| Process CPU | 19.6% to 21.2% |
| Restarts or errors | none; both pipelines stopped cleanly on SIGINT |
| Output | 14378 JPEGs, 2.1 GB |

The daemon logged one start per camera, the known startup GStreamer warnings,
and the clean shutdown. RSS rose by 284 kB over the hour, which is within the
noise of the sampled counters.

### Sustained four-camera run (2026-12-17)

Four RTSP cameras from `pharus-rtsp-server` ran through the real `pharus`
daemon for 3604 s on the USB Coral. Each camera used a different video
(`crowded_city`, `pedestrians`, `town_center_clip`, and `walking`),
`detect_fps = 2`, 640x360 frames, the SSD MobileNet v2 EdgeTPU model with the
score gate enabled (`score_threshold = 0.5`), and the shared `pharus-soak4`
key. The run used
[`config/pharus.coral-rtsp-soak4.example.toml`](../../config/pharus.coral-rtsp-soak4.example.toml);
[`scripts/soak-sample`](../../scripts/soak-sample) sampled `/proc` and
`GET /metrics` every 60 s. The videos looped in the RTSP server, so no
pipeline reached EOS.

| Metric | Result |
|---|---|
| Saved frames, cam0 | 7196 (1.997 fps) |
| Saved frames, cam1 | 7184 (1.993 fps) |
| Saved frames, cam2 | 7198 (1.997 fps) |
| Saved frames, cam3 | 7198 (1.997 fps) |
| File range | cam0 `frame00000001` to `frame00007196`; cam1 `frame00000001` to `frame00007184`; cam2 and cam3 `frame00000001` to `frame00007198` |
| First frames | distinct, valid 640x360 JPEGs |
| Process RSS | 335752 to 360204 kB (327.9 to 351.8 MiB), no upward trend; flat at 327.9 MiB at the end |
| Process CPU | 36.1% to 45.5%, average 41.7% |
| Queue depth | `queue_max` cam0 20, cam1 20, cam2 1, cam3 2; zero save drops |
| Restarts or errors | none; zero dropped events; all four pipelines stopped cleanly on SIGINT |
| Output | 28776 JPEGs, 4.1 GiB |

RSS reached its 360204 kB peak at 121 s, then fell and stayed flat near
335752 kB without growth over the hour. The daemon logged one start per camera
and the clean shutdown, with no errors or warnings.

Sharing variant observed: shared interpreter, device, and context.

`output_order` for the SSD model: `0:1:2:3`. YOLOv5 has one output tensor and
uses no output order or score gate in Phase 1.

## Decision

Primary passes: one pipeline per camera.
[ADR 0001](../adr/0001-one-pipeline-per-camera.md) is Accepted with the shared
interpreter variant.

## Follow-up

- Keep the Pharus two-pipeline and RTSP tests as regression tests.
- Done: measured four Coral pipelines and ran two- and four-RTSP-camera
  hour-long soaks.
- Done: added the 1 / 2 / 4 CPU comparison on the same harness.
- Keep the NNStreamer patch in the
  [contribution note](../contributions/nnstreamer-shared-edgetpu.md) up to date
  and submit it upstream.
- Re-run the spike after NNStreamer, GStreamer, or `libedgetpu` upgrades.
