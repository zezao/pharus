# Spike 0002: Pipeline Profiling Across Camera Counts

- Status: Done (1/2/4/8 matrix, gst-instruments fix, CPU attribution recorded)
- Date: 2026-12-16
- Branch: `test/pipeline-profiling`
- Related Spike: [Spike 0001](0001-shared-inference-on-usb-coral.md)
- Related ADRs: [ADR 0001](../adr/0001-one-pipeline-per-camera.md),
  [ADR 0002](../adr/0002-native-nnstreamer-components.md),
  [ADR 0009](../adr/0009-camera-statistics.md)

## Question

What does the full Pharus pipeline cost per element at 1, 2, 4, and 8 cameras
on the shared USB Coral EdgeTPU, and can gst-instruments be made reliable
enough to provide per-element CPU attribution for Pharus's multiple dynamic
GStreamer pipelines?

The work has two parts:

1. Run a built-in GStreamer tracer plus Pharus statistics across the camera
   matrix to get per-element wall latency, process CPU/RSS, drops, and saved
   frame counts.
2. Fix gst-instruments for Pharus's multi-pipeline, dynamic-pad pipelines, then
   rerun the same matrix for per-element CPU time and `%CPU` attribution.

## Current state (2026-12-16)

- Coral was detached from WSL, reattached with `scripts/coral-usbip --reset`,
  and re-enumerated as `18d1:9302`; EdgeTPU inference was verified with a
  short `gst-launch-1.0` pipeline.
- GStreamer 1.28.2, NNStreamer 2.7.2, libedgetpu 16.0tf2.19.1-1.ubuntu24.04
  (standard variant), WSL2 Ubuntu on x86_64.
- Built-in tracers work with Pharus (`latency`, `stats`, `rusage`, `leaks`,
  `dots`, `log`, `factories` are available from `coretracers`).
- gst-instruments 0.3.2 was cloned locally and built/installed to a local
  prefix outside the repo with Meson:
  `meson setup build --prefix=<local-prefix> -Dbuildtype=release`.
- gst-instruments works on a single EdgeTPU `gst-launch-1.0` pipeline. On
  Pharus with two RTSP camera pipelines it crashes with exit code 139 after
  the detector preflight pipeline, under both `LD_PRELOAD` and the
  `GST_TRACERS=instruments` plugin. The tracer plugin emits
  `gst_bin_iterate_recurse: assertion 'GST_IS_BIN (bin)' failed` before the
  crash.
- A preliminary 15 s two-camera run with display off (not a final result)
  showed `detector` median 15.7 ms / p95 48.6 ms, `jpegenc` around 5 ms, and
  large compositor/upstream-queue wait times that need a longer warm run to
  separate real bottlenecks from startup/backpressure effects.

## Environment to record

Record for the run summary:

- target architecture, OS, kernel;
- GStreamer version;
- NNStreamer version or commit;
- `libedgetpu` version and variant;
- Coral USB ID before/after first use;
- model file and SHA-256;
- Pharus commit and this spike's config files;
- whether gst-instruments was run through `LD_PRELOAD` or the tracer plugin,
  and the local patch commit/diff.

## Fixtures and assumptions

Use the workspace's local `pharus-demo.toml` as the config template (or start
from `config/pharus.coral-rtsp-demo.example.toml` and enable the full options
below):

- detector: `backend = "edgetpu"`, `device = "usb"`,
  `model = "models/yolov5s-int8-96_edgetpu.tflite"`,
  `labels = "models/coco_labels.txt"`, `score_threshold = 0.25`,
  shared `shared_key`, `gate = false`;
- full demo features: `metadata = true`, `raw_frames = true`,
  tracking enabled, SQLite index enabled, API enabled;
- `detect_fps = 2`, `width = 640`, `height = 360`, compositor latency 100 ms;
- `supervision.stats_interval_seconds = 1` for sampling;
- `output.display = false` for deterministic headless runs. The display
  pipeline is a separate pipeline and depends on WSLg/X11; it can be tested
  separately later if needed.

Generate configs under a temporary profiling directory outside the repo, one
per camera count (`1c.toml`, `2c.toml`, `4c.toml`, `8c.toml`), with:

- unique camera IDs (`cam1`, `cam2`, ...);
- unique RTSP ports starting at 8600 (`rtsp://127.0.0.1:860N/<id>`);
- per-run output root under `<profile-dir>/runs/<run>/`;
- a per-run SQLite index path;
- fixed loopback API bind (sequential runs; confirm the port is free and no
  old process is left).

### Video selection

`pharus-rtsp-server` serves H.264 MP4s through
`filesrc ! qtdemux ! identity sync=true ! rtph264pay`. Use H.264 clips only;
the other codecs fail at RTSP payloading.

| Order | Video | Codec | Resolution | FPS | Duration |
|---|---|---|---|---|---|
| 1 | `videos/crowded_city.mp4` | H.264 | 960x540 | 29.97 | 116 s |
| 2 | `videos/pedestrians.mp4` | H.264 | 960x540 | 29.97 | 21 s |
| 3 | `videos/town_center_clip.mp4` | H.264 | 1024x576 | 15 | 120 s |
| 4 | `videos/traffic1.mp4` | H.264 | 1024x576 | 15 | 306 s |
| 5 | `videos/traffic2.mp4` | H.264 | 1280x720 | 25 | 30 s |
| 6 | `videos/traffic4.mp4` | H.264 | 640x360 | 25 | 85 s |
| 7 | `videos/highway1.mp4` | H.264 | 1280x720 | 30 | 27 s |
| 8 | `videos/walking.mp4` | H.264 | 1280x720 | 29.97 | 117 s |

Excluded: `traffic3.mp4` (MPEG-4), `traffic5.mp4` (AV1),
`town_center_clip2.mp4` (HEVC), and `highway2.mp4` (redundant long clip).

Assign the first N clips in the table to N cameras:

- 1 camera: `crowded_city`
- 2 cameras: add `pedestrians`
- 4 cameras: add `town_center_clip`, `traffic1`
- 8 cameras: add `traffic2`, `traffic4`, `highway1`, `walking`

This intentionally uses distinct clips, so source decode cost differs slightly
between cameras (15/25/30 fps and 640x360 to 1280x720 before scaling). If a
cleaner scaling comparison is needed, repeat one clip per camera instead and
record that choice.

## Measurement procedure

For each camera count (1, 2, 4, 8) and each profiling mode:

1. Clean previous run output, SQLite index, logs, and trace directories.
2. Confirm no leftover `test-launch` processes and that all RTSP ports are free.
3. Start `target/release/pharus-rtsp-server <config>` and wait until every
   stream probe succeeds.
4. Start `target/release/pharus <config>` with the selected tracer environment.
5. Warm up for 15 s, then collect measurements for 60 s (extend to 120 s if
   p95/queue values are noisy).
6. Sample `/proc/<pid>/status` (VmRSS/VmHWM) and `/proc/<pid>/stat` (CPU
   ticks) approximately once per second during the measurement window.
7. Stop Pharus with SIGINT and wait for graceful shutdown so pipelines reach
   READY/NULL and trace files flush.
8. Stop `pharus-rtsp-server`; ensure its `test-launch` children are gone and
   ports are released.
9. Record disk usage and clean output before the next run.

Temporary artifacts live outside the repo:

```text
<profile-dir>/
  configs/
  runs/<mode>-<N>c/
    pharus.log
    rtsp.log
    traces/
    out/
    summary.json
```

## Phase 1: built-in tracer matrix

Run all four camera counts with:

```bash
GST_TRACERS="latency(flags=element)" \
GST_DEBUG="GST_TRACER:7" \
GST_DEBUG_NO_COLOR=1 \
target/release/pharus <profile-dir>/configs/<N>c.toml \
  > <profile-dir>/runs/builtin-<N>c/pharus.log 2>&1
```

Collect and analyze:

- **Pharus stats**: parse periodic and final `pharus[<id>]: stats:` lines.
  Compute measurement-window deltas for `frames_in`, `frames_out`, `dropped`,
  `detect_dropped`, `save_dropped`, `saved`, `rejected`, `detections`,
  `latency_ms`, `queue_max`, and tracking counters. Check `saved` against
  `detect_fps * duration` and confirm no missing cameras or restarts.
- **Element latency tracer**: parse `element-latency` records:
  `element=(string)<name>, time=(guint64)<ns>, ts=(guint64)<ns>`.
  Filter out the detector preflight (`tensorfilter0` etc.) and warmup using
  log/event timestamps; summarize count, median, p95, p99, max, and mean wall
  time per element name.
- **Process metrics**: VmRSS/VmHWM and CPU percent from `/proc` samples.
- **Reliability**: check logs for GStreamer errors, camera stall/reconnects,
  and saved-frame counts vs expected.

Interpretation notes:

- Built-in `element-latency` measures wall time inside the element, including
  waits/backpressure for queue, compositor, and blocking downstream elements.
- Pharus gives shared element names (`detector`, `comp`, `rate`, ...) to every
  camera pipeline, so the built-in tracer is aggregate by element name across
  cameras. Per-camera separation requires gst-instruments trace files.

Output a table per camera count and a per-element summary, plus per-camera
drops/saved frames. Use this as the wall-latency/backpressure baseline before
changing gst-instruments.

## Phase 2: fix gst-instruments

### Reproduction and diagnosis

1. Reproduce the crash on a minimal config:
   - single camera file:// or single RTSP camera;
   - compare `GST_TRACERS=instruments` plugin vs `LD_PRELOAD` libgstintercept;
   - run with `GST_DEBUG=GST_TRACER:7,instruments:7` and capture the first
     critical/segfault point.
2. Build a debug/ASan variant in the local gst-instruments clone if needed
   to get a backtrace or memory error. The crash has been observed under both
   call paths, so suspect code shared by both (`libs/gst/trace/spycommon.c`,
   `gsttrace.c`) as well as the tracer hooks in `plugins/tracers/gstinstruments.c`.
3. Check whether the failure appears with one camera, then with two; note
   whether it is triggered by `uridecodebin3`'s dynamic bins/pads or by two
   concurrent pipelines.

### Planned fixes

Likely fixes in the local gst-instruments clone (validate each against the
actual crash before changing all of them):

- **Null/pipeline safety**
  - Make `trace_heir` return only a real `GstPipeline` ancestor (or NULL),
    never a random top-level element or bin.
  - In `dump_hierarchy_info_if_needed`, return early if the pipeline is NULL
    or not a `GstBin`; guard `gst_bin_iterate_recurse` and iterator results.
  - Guard all tracer hooks and shared helpers against NULL sender/receiver
    pads, NULL pad parents, NULL peers, and unlinked/dynamic pads, especially
    after `get_source_pad` and `GST_PAD_PEER`.
  - In `do_element_change_state_post`, check `current_trace` and dump guards.
- **Thread safety**
  - Protect lazy `current_trace` creation and the global
    `pipeline_by_element`/hierarchy discovery table with a mutex (or make them
    per-pipeline). Streaming threads from multiple cameras and dynamic
    `uridecodebin3` elements access these concurrently.
  - Keep trace entry locking consistent and avoid deadlocks while holding the
    registry lock during GStreamer hierarchy iteration.
- **Multi-pipeline trace output**
  - Verify pipeline names are unique across Pharus's preflight and camera
    pipelines. Ensure each pipeline is dumped to a distinct filename (if
    names can collide, add a unique sequence/name suffix).
  - Ignore or clearly identify the short preflight trace file; do not let it
    overwrite a camera trace.
  - Verify dynamic elements created by `uridecodebin3` are included in the
    hierarchy/discovery data.
- **Tracer/report validation**
  - Confirm GStreamer 1.28 tracer hook signatures and that both
    `GST_TRACERS=instruments` and LD_PRELOAD produce equivalent usable traces.
  - Confirm `gst-report-1.0` columns: `TIME`/`%CPU` attribute thread CPU time
    per element (not EdgeTPU wall wait), so it complements the built-in wall
    latency tracer. Check `--hierarchy --types --memory` and `--dot` output.
  - Fix any gst-report bugs found (for example wrong window handling or
    missing entries) only if they block reliable per-element results.

### Rebuild and validation

- Rebuild/install into the local prefix:
  `ninja -C build && meson install -C build`.
- Validate on a simple EdgeTPU `gst-launch` pipeline first, then Pharus with
  1 camera, then 2 cameras; confirm graceful SIGINT produces complete trace(s)
  and `gst-report-1.0 <trace>` shows expected elements.
- Save the patch as a diff in the local gst-instruments clone (and note
  exact base commit). Do not modify the Pharus repo for this tool fix unless
  the user wants a vendored patch/script later.

## Phase 3: gst-instruments matrix

Run the same 1/2/4/8 camera configs with the fixed tracer:

```bash
GST_PLUGIN_PATH=<local-prefix>/lib/x86_64-linux-gnu/gstreamer-1.0 \
GST_TRACERS=instruments \
GST_DEBUG_DUMP_TRACE_DIR=<profile-dir>/runs/gstinstruments-<N>c/traces \
GST_DEBUG_NO_COLOR=1 \
target/release/pharus ...
```

For each run:

- collect one trace per pipeline; map trace files to cameras (pipeline name or
  startup order);
- run `gst-report-1.0` on each trace with `--from`/`--till` covering the
  measurement window, plus `--hierarchy --types --memory`; optionally render
  `--dot` graphs for a 1-camera reference;
- summarize per-element `%CPU`, `%TIME`, CPU time, and bytes for each camera
  count; where useful, aggregate across cameras;
- compare gst-instruments CPU attribution with the built-in tracer's wall
  latency/backpressure and process CPU/RSS;
- verify saved-frame counts and absence of pipeline errors at all counts.

## Deliverables

- Built-in tracer results for 1/2/4/8 cameras (wall latency, drops, saved
  frames, process CPU/RSS).
- Working local gst-instruments patch and trace/report output validation.
- gst-instruments per-element CPU/time results for 1/2/4/8 cameras.
- Summary of hotspots and any scaling limits observed at 8 cameras.
- Results recorded in this spike doc once runs are complete.


## Results (2026-12-16)

Raw configs, logs, traces, and reports are kept outside the repo. The raw
1-camera profiling graph from `gst-report-1.0 --dot --textpads` is saved as
[`docs/images/pipeline-profile-1c.dot`](../images/pipeline-profile-1c.dot).
The full graph rendered with Graphviz `dot` is saved at
[`docs/images/pipeline-profile-1c.svg`](../images/pipeline-profile-1c.svg)
(and [`docs/images/pipeline-profile-1c.png`](../images/pipeline-profile-1c.png));
the left-to-right layout preserves the full pipeline flow, with pad nodes and
element hierarchy included.

![1-camera pipeline profile](../images/pipeline-profile-1c.svg)

### Environment

- x86_64 WSL2, kernel `6.18.33.2-microsoft-standard-WSL2`, Ubuntu 26.04 LTS
  (actual environment; spike planned on Ubuntu 24.04);
- GStreamer 1.28.2, NNStreamer 2.7.2, `libedgetpu` 16.0tf2.19.1-1.ubuntu24.04
  (standard variant);
- Coral USB ID `18d1:9302` before and after; EdgeTPU `gst-launch-1.0` probe
  with the 10-buffer `yolov5s-int8-96_edgetpu.tflite` pipeline exited 0;
- model SHA-256
  `de79282b22e848f2d6c715fbceb32e4cda89ba32b7c858a06b9b83a9653e245a`;
- Pharus commit `c21940b` on `test/pipeline-profiling`; generated configs are
  `configs/{builtin,gstinstruments}-{1,2,4,8}c.toml`;
- gst-instruments base `0fdaed3fbabe272e02cfc3b0a956b36da9f4ce63` with a local
  patch; Phase 3 used the tracer plugin (`GST_TRACERS=instruments` via
  `GST_PLUGIN_PATH`), with `LD_PRELOAD` validated separately.

### Phase 1: built-in latency tracer and Pharus stats

Measurement window is 60 s after a 15 s warmup from camera pipeline start.
Pharus stats deltas (`save_dropped=0` at all counts; other drops are expected
2 fps `detect_dropped` plus `rejected` no-detection frames):

| Cameras | CPU % | CPU s | RSS mean MiB | Saved / max | detect_dropped | rejected | detector wall med/p95 ms | jpegenc wall med/p95 ms | avdec wall med/p95 ms |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 61.5 | 36.9 | 209 | 80 / 121 | 1693 | 41 | 10.1 / 12.3 | 4.6 / 7.4 | 35.5 / 37.8 |
| 2 | 136.9 | 82.1 | 325 | 201 / 240 | 3371 | 41 | 10.6 / 23.0 | 6.3 / 8.5 | 35.8 / 38.9 |
| 4 | 233.6 | 140.1 | 399 | 341 / 481 | 4935 | 141 | 10.7 / 20.1 | 5.1 / 8.1 | 36.4 / 82.9 |
| 8 | 627.5 | 376.7 | 631 | 700 / 964 | 11066 | 261 | 12.1 / 31.8 | 6.7 / 22.8 | 2.6 / 72.6 |

- `comp` wall latency was bimodal at 4/8 cameras: roughly 60% ~0.5–1 ms and
  40% ~550–680 ms, with queue p99 blocking spikes; this is wall
  waiting/backpressure, not CPU work.
- 8c per-camera saved/120: cam1 82, cam2 120, cam3 80, cam4 53, cam5 121,
  cam6 107, cam7 18 (sparse detections, 103 rejected), cam8 119.
- No missing cameras, restarts, GStreamer warnings/criticals, or leftover
  processes/ports; every run exited 0 on SIGINT.
- Phase 1 process CPU is dominated by the built-in tracer’s
  `GST_DEBUG=GST_TRACER:7` text logging overhead, not pipeline compute.

### Phase 2: gst-instruments fixes

Reproduced `exit 139` on one Pharus camera. ASan backtrace hit
`do_push_buffer_pre` at `GST_PAD_PARENT(NULL receiver_pad)` after a dynamic
`multiqueue` push; the non-ASan path also logged the
`gst_bin_iterate_recurse: GST_IS_BIN` assertion when `trace_heir` returned a
non-pipeline top-level object. Fixes in the local patch:

- `trace_heir` returns only a real `GstPipeline` ancestor or NULL; hierarchy
  discovery guards NULL/non-bin pipelines, iterators, and dynamic pads;
- all tracer hooks and shared helpers guard NULL pads/parents/peers and
  unlinked/dynamic pads, including list and pull paths;
- trace creation, hierarchy discovery, filename assignment, and trace entry
  timing are thread-safe; hierarchy iteration happens outside the registry
  lock; discovered objects are referenced to avoid pointer-reuse collisions;
- distinct trace filenames are allocated per pipeline (collision suffixing),
  keeping the short preflight trace separate from camera traces;
- `gst-report`/graveyard upstack accounting now uses thread CPU time instead
  of wall timestamps, so `%CPU`/`TIME` report CPU time and plugin vs
  LD_PRELOAD reports agree (and no longer attribute idle/EdgeTPU waits as
  element CPU).

Validated on the simple EdgeTPU `gst-launch-1.0` pipeline, then Pharus 1 and
2 cameras, under both the tracer plugin and `LD_PRELOAD`, plus an ASan build;
SIGINT produced complete traces and `gst-report-1.0` with
`--from/--till --hierarchy --types --memory` and `--dot` (1c reference)
worked.

### Phase 3: gst-instruments matrix

Camera traces were mapped by source fps/resolution and saved-frame bytes
(`pipeline0.gsttrace` is the preflight; 1/2/4/8 camera runs produced 2/3/5/9
trace files); measurement window was mapped into trace time via the
preflight trace and mtime. All runs exited 0, had no GStreamer or Pharus
errors, `save_dropped=0`, and saved counts within the 2 fps * window bound
(±2 frame snapshot quantization); 8c saved 702 frames vs 700 in Phase 1.

| Cameras | Phase 3 CPU % | CPU s | RSS start→end MiB | Attributed CPU s | avdec CPU s | videoconvert CPU s | videoscale CPU s | jpegenc CPU s | detector CPU s | comp CPU s |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 10.3 | 6.2 | 218→270 | 5.68 | 2.18 | 0.78 | 0.73 | 0.28 | 0.019 | 0.13 |
| 2 | 24.1 | 14.4 | 346→465 | 13.53 | 5.51 | 1.71 | 1.63 | 0.58 | 0.046 | 0.31 |
| 4 | 37.6 | 22.6 | 434→650 | 21.02 | 8.25 | 2.63 | 2.47 | 1.22 | 0.089 | 0.48 |
| 8 | 82.8 | 49.7 | 719→1376 | 46.77 | 17.67 | 6.73 | 4.96 | 2.36 | 0.168 | 1.00 |

- gst-report attributes ~91–94% of Phase 3 process CPU. Phase 3 process CPU is
  6–7x lower than Phase 1 because Phase 1’s `GST_DEBUG` text logging dominated
  its CPU; Phase 3 RSS grows with buffered binary trace entries (8c
  +~650 MiB, 1.85 GiB of traces).
- CPU hotspots scale linearly with cameras: software H.264 decode
  (`avdec_h264`, ~37–40% of attributed CPU), video conversion/scaling
  (`videoconvert` + `videoscale`, ~23%), and JPEG encode (~5–6%); `queue`,
  RTP/jitterbuffer, compositor, and tensor filter CPU are small.
- Wall latency and CPU attribution separate clearly: `detector` waits ~10–12
  ms median per inference (EdgeTPU wait) but uses only ~0.02–0.03 s CPU per
  camera over 60 s; `comp`/`queue` high wall times are blocking/backpressure
  while consuming little CPU (~0.13–1.0 s total). JPEG encode and software
  decode show both meaningful wall time and CPU time, with 8c detector p95
  rising to 31.8 ms (p99 52.2 ms) and jpegenc p95 to 22.8 ms under 8-camera
  load.
- Scaling limit at 8 cameras is CPU-side software video processing (decode,
  color conversion, scaling), not the shared USB EdgeTPU or saving path;
  tracing overhead itself is memory-heavy in gst-instruments.
