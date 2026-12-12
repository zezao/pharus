# ADR 0004: Detector Backends and Hardware

- Status: Accepted
- Date: 2026-12-11
- Related RFC: [RFC 0001](../rfc/0001-phase1-detection-frames.md)

## Context

The target accelerator is a Coral EdgeTPU. The author has the **USB**
accelerator. The POC used a PCIe/M.2 Coral and set `device_type:pci`.

Phase 1 also has to be runnable by someone with no Coral and no camera.

The Coral software ecosystem is mostly community-maintained now. The official
`pycoral` package has not kept up with recent Python versions, and the PCIe
driver needs patches on newer kernels. The USB accelerator does not use that
kernel driver.

## Decision

Support three detector configurations through one setting, `[detector]`:

| `backend` | `device` | `tensor_filter` properties | Use |
|---|---|---|---|
| `edgetpu` | `usb` (default) | `framework=edgetpu custom=device_type:usb` | Phase 1 target |
| `edgetpu` | `pci` | `framework=edgetpu custom=device_type:pci` | Supported by config, not a test target |
| `cpu` | not allowed | `framework=tensorflow-lite` | Development, demos, strangers |

- `device` is only valid with `backend = "edgetpu"`, and defaults to `usb`.
- All cameras use one detector configuration and share one Coral
  device/context. Whether NNStreamer also shares one model interpreter depends
  on the subplugin and is measured by Spike 0001
  ([ADR 0001](0001-one-pipeline-per-camera.md)).
- The EdgeTPU backend needs an EdgeTPU-compiled model. The CPU backend needs the
  plain (non-EdgeTPU) version of the same model, because the compiled model
  contains a custom op that only the accelerator runs. The config points to
  the right file for each backend.
- Pharus does not use `pycoral`. NNStreamer's `edgetpu` subplugin loads
  `libedgetpu` directly. The POC's `pycoral` call, which read the model's input
  size and output order, is replaced by config values (`input_width`,
  `input_height`, `output_order`).
- The default model is `ssd_mobilenet_v2_coco_quant_postprocess` with a
  300x300 input, the POC's model. Other models and detectors are on the
  roadmap.

### USB notes (to confirm on the target)

- Install `libedgetpu` and add a udev rule so the user can open the device.
  The `gasket`/`apex` kernel driver and `/dev/apex_0` belong to the PCIe
  version and are not needed.
- The USB accelerator is commonly reported to re-enumerate under a different
  USB ID after its first initialization. This can break udev rules and
  container device passthrough written for the initial ID. The
  [setup guide](../setup.md) documents the working rule.
- `libedgetpu` comes in a standard and a maximum-frequency variant. The
  maximum one runs hotter. Use the standard one by default.
- USB 3 has plenty of bandwidth for this workload: a 300x300 RGB frame is about
  270 KB.

## Consequences

Positive:

- The USB Coral works without the kernel driver problems.
- Anyone can run the demo on a CPU.
- Swapping the detector later is a configuration change at the `tensor_filter`
  boundary.

Negative:

- Two model files must be kept in sync (EdgeTPU and CPU), and their detections
  differ slightly, so tests must not compare exact scores.
- `libedgetpu` is community-maintained. A version or distribution change can
  break the setup.
- `output_order` must be set correctly for the model. The spike prints the real
  output tensors to confirm.

## Alternatives Considered

### Auto-detect the device type

Rejected for Phase 1. An explicit setting is easier to debug.

### Keep `pycoral` for model introspection

Rejected. It ties the project to the Python versions `pycoral` supports and
duplicates information that is easy to put in config.

### PCI as the default

Rejected. The author's device is USB.

### Ship only the EdgeTPU backend

Rejected. It makes the project impossible to run without hardware and hard to
test automatically.

## Follow-up

- Done: the target versions and the USB firmware re-enumeration are recorded in
  [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md) and the
  [setup guide](../setup.md).
- Add other backends through `tensor_filter` (roadmap F1).
