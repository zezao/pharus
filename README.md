# Pharus

Pharus is a small Rust daemon that watches video sources, detects objects on a
shared Coral EdgeTPU, and saves the frames that contain a detection to disk.
GStreamer and NNStreamer do all the media work. Rust only reads the config,
builds the pipelines, and keeps them alive.

It is inspired by Frigate's video pipeline, but it does not try to match
Frigate's features. Everything beyond saving detection frames is listed in the
[roadmap](docs/roadmap.md).

The only Latin name in the project is **Pharus**. Everything else uses
descriptive English names.

## Status

Phase 1 is implemented and hardware-validated on the USB Coral. The Rust daemon
builds one NNStreamer pipeline per camera in one process, shares one EdgeTPU
model through the patched `shared-tensor-filter-key` subplugin, and saves
annotated detection frames. The CPU backend and the single-pipeline fallback
remain available.

The final validation on 2026-12-12 recorded:

| Check | Result |
|---|---|
| 1, 2, and 4 pipelines at 5 fps on one Coral | Pass. 100% of frames inferred; 4-pipeline median 18.4 ms, p95 35.7 ms, RSS 207.8 MiB |
| Two RTSP cameras for one hour | Pass. 7195 and 7183 frames at 2 fps; RSS 171.5 MiB; no restarts or errors. See [Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md#sustained-two-camera-run-2026-12-12) |

[Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md) has the method
and full tables. [ADR 0001](docs/adr/0001-one-pipeline-per-camera.md) records
the topology decision.

## Quick start

The [setup guide](docs/setup.md) covers Debian/Ubuntu, Rust, GStreamer,
NNStreamer, the Coral runtime, and WSL2. The demo models, labels, and videos
are local assets; [`samples/README.md`](samples/README.md) lists the expected
names and licensing.

CPU backend on a file, no camera or Coral:

```bash
cp config/pharus.demo-cpu.example.toml config/pharus.toml
$EDITOR config/pharus.toml
cargo run --release -- config/pharus.toml
```

Coral backend on the RTSP loopback demo, two terminals:

```bash
scripts/build-rtsp-test-launch
# terminal 1
cargo run --release --bin pharus-rtsp-server -- config/pharus.coral-rtsp-demo.example.toml
# terminal 2
cargo run --release -- config/pharus.coral-rtsp-demo.example.toml
```

## What Phase 1 does

```
RTSP camera or video file
   ─► decode ─► rate limit ─► detect (shared Coral, or CPU)
   ─► frame has a detection above the threshold?
          yes ─► draw boxes ─► JPEG ─► detections/<camera-id>/frame00000001.jpg
```

- Primary topology: one pipeline per camera, so a failing camera reconnects
  without touching the others. Spike 0001 passed; the single-pipeline fallback
  remains documented.
- One Coral device shared by all cameras. USB by default, PCI as an option, and
  a CPU backend so anyone can run it without hardware. The patched EdgeTPU
  subplugin also shares one model interpreter per `shared-tensor-filter-key`.
- Native NNStreamer components for detection, box drawing, gating, and saving.
- The display branch runs at the source frame rate. Detection and saved JPEGs
  stay at `detect_fps` through separate `videorate` elements.

## Layout

```
Cargo.toml
src/
  lib.rs          # public API for the daemon and tests
  main.rs         # startup, detector preflight, signal handling
  config.rs       # TOML config and validation
  model.rs        # TFLite inspection and detector resolution
  pipeline.rs     # renders the pipeline template, finds the start index
  camera.rs       # one supervisor thread per camera
  bin/
    pharus_rtsp_server.rs  # looping RTSP demo server for local videos
tests/            # CPU, Coral, RTSP, compositor, and lifecycle tests
tools/rtsp-test-launch/ # vendored gst-rtsp-server test-launch source
spikes/shared-detector/ # contention harness used by Spike 0001
scripts/          # coral-usbip and the RTSP test-server build helper
config/
  pharus.coral-usb.example.toml
  pharus.coral-rtsp-demo.example.toml
  pharus.demo-cpu.example.toml
  pharus.rtsp-demo.example.toml
  pharus.yolov5.example.toml
samples/          # local-asset instructions and expected layout
docs/
  setup.md        # Ubuntu/Debian, Coral, NNStreamer, RTSP demo
  roadmap.md
  rfc/
  adr/
  spikes/
  contributions/
```

## RTSP demo server

`pharus-rtsp-server` serves the cameras of a Pharus TOML as local RTSP streams,
so the live path can be exercised without a camera. A camera with an
`rtsp://` URI is served at that URI; its `video` field names the local file. A
`file://` camera is served on `[rtsp_server].base_port` with its ID as the
mount. Videos loop by default.

Build the small `gst-rtsp-server` helper once, then start the streams:

```bash
scripts/build-rtsp-test-launch
cargo run --release --bin pharus-rtsp-server -- config/pharus.rtsp-demo.example.toml
```

Keep that command running and use the same TOML with the daemon in another
terminal:

```bash
cargo run --release -- --display config/pharus.rtsp-demo.example.toml
```

The tool probes every stream before reporting it. If one source cannot be
served, it exits non-zero and stops the streams it already started. The build
helper uses a system `gstreamer-rtsp-server` when available, otherwise it
extracts the Ubuntu packages into `target/rtsp-tools`.

## Documentation

- [Setup Guide: Ubuntu and Debian](docs/setup.md)
- [RFC 0001: Pharus Phase 1, Detection Frames](docs/rfc/0001-phase1-detection-frames.md)
- [ADR 0001: One Pipeline per Camera with a Shared Detector](docs/adr/0001-one-pipeline-per-camera.md)
- [ADR 0002: Native NNStreamer Components](docs/adr/0002-native-nnstreamer-components.md)
- [ADR 0003: A Thin Rust Supervisor](docs/adr/0003-thin-rust-supervisor.md)
- [ADR 0004: Detector Backends and Hardware](docs/adr/0004-detector-backends-and-hardware.md)
- [ADR 0005: Saved-Frame Output](docs/adr/0005-saved-frame-output.md)
- [Spike 0001: Shared Inference on the USB Coral](docs/spikes/0001-shared-inference-on-usb-coral.md)
- [Upstream Contribution: Shared EdgeTPU Models](docs/contributions/nnstreamer-shared-edgetpu.md)
- [Demo assets and licenses](samples/README.md)
- [Roadmap: Possible Later](docs/roadmap.md)

## Target environment

- GStreamer 1.20 or newer. The target was validated with GStreamer 1.28.2.
- NNStreamer with the `tensor_filter` subplugins you use:
  - `edgetpu` for the Coral, built from the shared-model branch until the patch
    is upstream;
  - `tensorflow-lite` for the CPU backend.
- `libedgetpu` and a udev rule for the USB Coral. The target used
  `16.0tf2.19.1-1` (standard).
- A Rust toolchain. The target used Rust 1.100.1 through asdf.
- GStreamer development packages and `pkg-config`.
- On WSL2, `usbipd-win` and [`scripts/coral-usbip`](scripts/coral-usbip).

Package names and versions are in the [setup guide](docs/setup.md).

## Known limitations

- Multiple `ximagesink` windows overlap. `ximagesink` is the working WSLg sink;
  `xvimagesink` fails Xv initialisation, and `autovideosink` may pick
  `glimagesink` with awkward window handling. Run one display camera at a time
  until the tiled display lands.
- Phase 1 has no disk cap, cooldown, or retention. See the warning below.
- Each camera is decoded at its native frame rate even when detecting at 2 fps.
  Use the camera's sub-stream. Hardware decoding is on the roadmap.
- The saved frame is stretched to the configured `width` and `height`. Set
  those to the camera's aspect ratio.

## Warning: disk use

Phase 1 has no disk cap and no cooldown between saved frames. While an object
stays in view, every detect frame is saved. At 5 frames per second and roughly
100 KB per JPEG, that is about 40 GB per day per camera in the worst case.

Until the disk safeguards from the roadmap exist:

- keep `detect_fps` low (1 or 2 is plenty for snapshots);
- watch the disk, and delete old folders by hand.

## Immediate next steps

1. Submit the EdgeTPU shared-model patch upstream, then re-run the setup guide
   against the packaged NNStreamer.
2. Optional display work: a single tiled window across cameras, or a
   `gtksink` fleet with sane window placement.
3. Start on the roadmap's disk safeguards and the public benchmark table.
