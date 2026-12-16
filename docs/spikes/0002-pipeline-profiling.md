# Spike 0002: Pipeline Profiling Across Camera Counts

- Status: Planned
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
- gst-instruments 0.3.2 was cloned to `/tmp/opencode/gst-instruments` and
  built/installed to `/tmp/opencode/gst-instruments/prefix` with Meson:
  `meson setup build --prefix=/tmp/opencode/gst-instruments/prefix -Dbuildtype=release`.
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

Generate configs under `/tmp/opencode/pharus-profile/configs/`, one per camera
count (`1c.toml`, `2c.toml`, `4c.toml`, `8c.toml`), with:

- unique camera IDs (`cam1`, `cam2`, ...);
- unique RTSP ports starting at 8600 (`rtsp://127.0.0.1:860N/<id>`);
- per-run output root under `/tmp/opencode/pharus-profile/runs/<run>/`;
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
/tmp/opencode/pharus-profile/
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
target/release/pharus /tmp/opencode/pharus-profile/configs/<N>c.toml \
  > /tmp/opencode/pharus-profile/runs/builtin-<N>c/pharus.log 2>&1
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
2. Build a debug/ASan variant under `/tmp/opencode/gst-instruments` if needed
   to get a backtrace or memory error. The crash has been observed under both
   call paths, so suspect code shared by both (`libs/gst/trace/spycommon.c`,
   `gsttrace.c`) as well as the tracer hooks in `plugins/tracers/gstinstruments.c`.
3. Check whether the failure appears with one camera, then with two; note
   whether it is triggered by `uridecodebin3`'s dynamic bins/pads or by two
   concurrent pipelines.

### Planned fixes

Likely fixes in `/tmp/opencode/gst-instruments` (validate each against the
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
  `ninja -C /tmp/opencode/gst-instruments/build && meson install -C /tmp/opencode/gst-instruments/build`.
- Validate on a simple EdgeTPU `gst-launch` pipeline first, then Pharus with
  1 camera, then 2 cameras; confirm graceful SIGINT produces complete trace(s)
  and `gst-report-1.0 <trace>` shows expected elements.
- Save the patch as a diff under `/tmp/opencode/gst-instruments/` (and note
  exact base commit). Do not modify the Pharus repo for this tool fix unless
  the user wants a vendored patch/script later.

## Phase 3: gst-instruments matrix

Run the same 1/2/4/8 camera configs with the fixed tracer:

```bash
GST_PLUGIN_PATH=/tmp/opencode/gst-instruments/prefix/lib/x86_64-linux-gnu/gstreamer-1.0 \
GST_TRACERS=instruments \
GST_DEBUG_DUMP_TRACE_DIR=/tmp/opencode/pharus-profile/runs/gstinstruments-<N>c/traces \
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
