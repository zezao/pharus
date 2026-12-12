# Pharus

Pharus is a small Rust daemon that watches video sources, detects objects on a
shared Coral EdgeTPU, and saves the frames that contain a detection to disk.
GStreamer and NNStreamer do all the media work. Rust only reads the config,
builds the pipelines, and keeps them alive.

It is inspired by Frigate's video pipeline, but it does not try to match
Frigate's features. Everything beyond saving detection frames is listed in the
[roadmap](docs/roadmap.md).

## Status

Phase 1 is in the design stage. The repository contains the specification, the
decision records, and the plan for the first spike. Implementation starts after
the RFC is approved. The first technical question, whether one detector can be
shared by several pipelines, is answered by
[Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md).

## What Phase 1 does

```
RTSP camera or video file
   ─► decode ─► rate limit ─► detect (shared Coral, or CPU)
   ─► frame has a detection above the threshold?
          yes ─► draw boxes ─► JPEG ─► detections/<camera-id>/frame00000001.jpg
```

- One pipeline per camera. A failing camera reconnects without touching the
  others.
- One detector shared by all cameras. USB Coral by default, PCI as an option,
  and a CPU backend so anyone can run it without hardware.
- Native NNStreamer components for detection, box drawing, gating, and saving.

## Planned layout

```
Cargo.toml
src/
  main.rs         # startup, signal handling
  config.rs       # TOML config and validation
  pipeline.rs     # renders the pipeline template, finds the start index
  camera.rs       # one supervisor thread per camera
config/
  pharus.coral-usb.example.toml
  pharus.demo-cpu.example.toml
samples/          # short sample clip and instructions (added in M2)
docs/
  roadmap.md
  rfc/
  adr/
  spikes/
```

## Documentation

- [RFC 0001: Pharus Phase 1, Detection Frames](docs/rfc/0001-phase1-detection-frames.md)
- [ADR 0001: One Pipeline per Camera with a Shared Detector](docs/adr/0001-one-pipeline-per-camera.md)
- [ADR 0002: Native NNStreamer Components](docs/adr/0002-native-nnstreamer-components.md)
- [ADR 0003: A Thin Rust Supervisor](docs/adr/0003-thin-rust-supervisor.md)
- [ADR 0004: Detector Backends and Hardware](docs/adr/0004-detector-backends-and-hardware.md)
- [ADR 0005: Saved-Frame Output](docs/adr/0005-saved-frame-output.md)
- [Spike 0001: Shared Inference on the USB Coral](docs/spikes/0001-shared-inference-on-usb-coral.md)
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

1. Run [Spike 0001](docs/spikes/0001-shared-inference-on-usb-coral.md) on the
   target. It decides between the per-camera and the single-pipeline topology.
2. In parallel, start milestone M2 of the RFC: one camera, CPU backend, file
   source.
