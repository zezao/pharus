# Pharus

Pharus is a small Rust daemon that watches video sources, detects objects on a
shared Coral EdgeTPU, and saves the frames that contain a detection to disk.
GStreamer and NNStreamer do all the media work. Rust only reads the config,
builds the pipelines, and keeps them alive.

It is inspired by Frigate's video pipeline, but it does not try to match
Frigate's features. Everything beyond saving detection frames is listed in the
[roadmap](docs/roadmap.md).

## Status

Phase 1 is implemented. The Rust daemon builds one NNStreamer pipeline per
camera in one process, shares one EdgeTPU model through the patched
`shared-tensor-filter-key` subplugin, and saves annotated detection frames.
[Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md) observed the
shared-interpreter variant on the USB Coral. The CPU backend and the
single-pipeline fallback remain available.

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
tests/            # CPU, Coral, RTSP, compositor, and lifecycle tests
tools/rtsp-test-launch/ # vendored gst-rtsp-server test-launch source
scripts/          # coral-usbip and the RTSP test-server build helper
config/
  pharus.coral-usb.example.toml
  pharus.demo-cpu.example.toml
  pharus.rtsp-demo.example.toml
  pharus.yolov5.example.toml
samples/          # short sample clip and instructions (added in M2)
docs/
  roadmap.md
  rfc/
  adr/
  spikes/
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
cargo run --bin pharus-rtsp-server -- /tmp/pharus-demo.toml
```

Keep that command running and use the same TOML with the daemon in another
terminal:

```bash
cargo run --release -- --display /tmp/pharus-demo.toml
```

The tool probes every stream before reporting it. If one source cannot be
served, it exits non-zero and stops the streams it already started. The build
helper uses a system `gstreamer-rtsp-server` when available, otherwise it
extracts the Ubuntu packages into `target/rtsp-tools`.

## Documentation

- [RFC 0001: Pharus Phase 1, Detection Frames](docs/rfc/0001-phase1-detection-frames.md)
- [ADR 0001: One Pipeline per Camera with a Shared Detector](docs/adr/0001-one-pipeline-per-camera.md)
- [ADR 0002: Native NNStreamer Components](docs/adr/0002-native-nnstreamer-components.md)
- [ADR 0003: A Thin Rust Supervisor](docs/adr/0003-thin-rust-supervisor.md)
- [ADR 0004: Detector Backends and Hardware](docs/adr/0004-detector-backends-and-hardware.md)
- [ADR 0005: Saved-Frame Output](docs/adr/0005-saved-frame-output.md)
- [Spike 0001: Shared Inference on the USB Coral](docs/spikes/0001-shared-inference-on-usb-coral.md)
- [Upstream Contribution: Shared EdgeTPU Models](docs/contributions/nnstreamer-shared-edgetpu.md)
- [Roadmap: Possible Later](docs/roadmap.md)

## Target environment

- GStreamer 1.20 or newer, with the plugins needed to decode your cameras
- NNStreamer, with the `tensor_filter` subplugins you use
  - `edgetpu` for the Coral
  - `tensorflow-lite` for the CPU backend
- `libedgetpu` and a udev rule, for the USB Coral
- A Rust toolchain
- GStreamer development packages and `pkg-config`

Package names and versions are filled in by the setup guide in milestone M6.

## Warning: disk use

Phase 1 has no disk cap and no cooldown between saved frames. While an object
stays in view, every detect frame is saved. At 5 frames per second and roughly
100 KB per JPEG, that is about 40 GB per day per camera in the worst case.

Until the disk safeguards from the roadmap exist:

- keep `detect_fps` low (1 or 2 is plenty for snapshots);
- watch the disk, and delete old folders by hand.

## Immediate next steps

1. Measure the four-pipeline latency curve and run two RTSP cameras for one
   hour on the target.
2. Submit the EdgeTPU shared-model patch upstream, then update the setup guide.
3. Add the demo clip and finish milestone M6 of the RFC.
