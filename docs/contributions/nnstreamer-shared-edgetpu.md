# Upstream Contribution: `shared-tensor-filter-key` for the EdgeTPU Subplugin

- Status: Implemented and reviewed on the local feature branch; ready for
  upstream submission after the test-coverage note below; not pushed
- Target project: NNStreamer
- Related: [RFC 0001](../rfc/0001-phase1-detection-frames.md),
  [ADR 0001](../adr/0001-one-pipeline-per-camera.md),
  [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md)

## Goal

Make NNStreamer's `shared-tensor-filter-key` property work with the EdgeTPU
subplugin. Several `tensor_filter framework=edgetpu` elements in one process
should share one loaded model and one EdgeTPU context, with invocations
serialized so results stay correct.

This is a generic NNStreamer feature, not Pharus-specific code. It belongs in
NNStreamer and should be submitted upstream.

## Why this is a good contribution

- The property already exists in `tensor_filter_common.c` for every subplugin.
- The TensorFlow Lite subplugin already implements the shared-model lifecycle
  with `nnstreamer_filter_shared_model_get`, `insert_and_get`, and `remove`.
- The EdgeTPU subplugin does not use the helpers; it opens the device and
  builds an interpreter per filter.
- The feature is useful outside Pharus: any application with several
  pipelines per process can avoid duplicate model loads and duplicate device
  contexts.
- The change is local to the subplugin plus tests and documentation.

## Submission readiness

Reviewed on 2026-12-12:

- Branch: `feature/edgetpu-shared-tensor-filter-key`.
- Commit: `bc02a65d`, based on upstream `526d59de`.
- Author and `Signed-off-by` are both `zebaretta <ze.baretta@gmail.com>`; the
  DCO check passes and `git show --check bc02a65d` is clean.
- `clang-format-21 --dry-run --Werror` passes on the changed C++ files inside
  `tools/docker/EdgeTpuBuild`. The Dockerfile builds successfully.
- The target tests pass sequentially on the USB Coral:

  ```text
  1/3 nnstreamer:unittest_filter_common       OK   0.79s
  2/3 nnstreamer:unittest_filter_shared_model OK   2.83s
  3/3 nnstreamer:unittest_edgetpu             OK  26.79s
  Ok: 3  Fail: 0
  ```

- Files in the patch: `tensor_filter_edgetpu.cc`, the EdgeTPU unit tests and
  their Meson timeout, the shared-model paragraph in
  `Documentation/writing-subplugin-tensor-filter.md`, and the reproducible
  `tools/docker/EdgeTpuBuild` environment.

Open items before submission:

- NNStreamer asks for at least as many new negative tests as positive ones.
  The current patch adds six positive tests and two negative tests
  (`differentModelNotShared_n`, `differentDeviceTypeNotShared_n`). Consider
  adding negative cases for a different key not sharing, a missing model
  failing without registering an entry, an invalid custom property with a
  shared key, and the reversed dummy/USB device order. Add them in a new
  DCO-signed commit; do not amend `bc02a65d` after it is published.
- The commit body paragraphs are 278, 231, and 176 columns. Reflow them to
  about 72 columns when preparing the final branch. Do not amend the commit if
  it has already been pushed. Suggested message:

  ```text
  [Filter/EdgeTPU] Implement shared-tensor-filter-key

  Share one loaded model, EdgeTPU context, and interpreter between the
  tensor_filter instances that use the same shared-tensor-filter-key. The
  shared object owns the model, context, and interpreter. Invocations are
  serialized with a mutex because a TFLite interpreter is stateful.

  Instances with a different model path or device type fall back to a private
  model instead of sharing the wrong one. The last instance releases the
  shared object. Keep the existing private-model path and dummy device mode
  unchanged.

  Add lifecycle, restart, concurrent invoke, and USB sharing tests, update the
  subplugin documentation, and add the Docker build environment used to build
  and test the subplugin.

  Signed-off-by: zebaretta <ze.baretta@gmail.com>
  ```

## Current behavior

In the current NNStreamer tree:

- `tensor_filter_common.c` defines the property and the shared-model table.
- `tensor_filter_tensorflow_lite.cc` uses the shared-model helpers.
- `tensor_filter_edgetpu.cc` calls `OpenDevice()` and
  `BuildEdgeTpuInterpreter()` per instance, with no shared-key handling.

With one pipeline per camera, this means N model loads and N interpreters.
Whether the EdgeTPU device/context is shared depends on libedgetpu. That is
what Spike 0001 measures before the patch is required.

## Patch design

### Shared object

Add a shared model representation holding everything that should be shared:

```cpp
struct SharedEdgeTpuModel {
  std::unique_ptr<tflite::FlatBufferModel> model;
  std::shared_ptr<edgetpu::EdgeTpuContext> context;
  std::unique_ptr<tflite::Interpreter> interpreter;
  GMutex invoke_lock;
  std::string model_path;
  edgetpu_subplugin_device_type device_type;
};
```

Initialize and clear `invoke_lock` in the shared object's constructor and
destructor.

### Configure

In `configure_instance()`:

1. Read `prop->shared_tensor_filter_key` into an instance member.
2. If the key is absent, keep the current private-model behavior.
3. If the key is present:
   - lock the shared-model table;
   - call `nnstreamer_filter_shared_model_get(this, key)`;
   - if no entry exists, create `SharedEdgeTpuModel`, call `OpenDevice()`
     once, build the interpreter, and insert it with
     `nnstreamer_filter_shared_model_insert_and_get()`;
   - unlock the table;
   - verify the stored model path and device type match the new instance;
   - if they do not match, log a warning and fall back to a private model
     instead of silently sharing the wrong model;
   - point the instance at the shared interpreter and copy the input/output
     tensor info.

Only the shared object should own the model, context, and interpreter.

### Invoke

A TFLite interpreter is stateful. Sharing it requires serialization:

```cpp
g_mutex_lock(&shared->invoke_lock);

/* assign input/output tensor pointers */
status = interpreter->Invoke();

/* clear the pointers as the current subplugin does */
g_mutex_unlock(&shared->invoke_lock);
```

Use the same lock for every instance that refers to the shared object.
Without it, concurrent camera pipelines can overwrite each other's input or
output pointers.

### Cleanup

- If the instance used a shared key, call
  `nnstreamer_filter_shared_model_remove(this, key, free_callback)`.
- Do not free the shared model from an individual instance.
- The last instance invokes the free callback, which deletes the shared object
  and clears the mutex.
- Keep the existing per-instance cleanup for the private-model path.

### Device type and model mismatch

Do not share when:

- the model paths differ;
- the device types differ (`usb`, `pci`, `dummy`);
- the key is present but the model cannot be loaded.

The TensorFlow Lite subplugin already treats a model-path mismatch as a reason
not to share. Mirror that behavior and log clearly.

## Tests

Tests added in `tests/nnstreamer_filter_edgetpu/unittest_edgetpu.cc`:

| Case | Covers |
|---|---|
| `sameKeySharesModel` | Two dummy instances share one representation; the first close keeps it, the last close releases it. |
| `differentModelNotShared_n` | Same key, different models fall back to private models and log a warning. |
| `differentDeviceTypeNotShared_n` | USB and dummy with the same key do not share. |
| `restartWhileShared` | 20 restarts keep the other instance's interpreter valid. |
| `restartReleasesModel` | The last close releases the entry for a fresh open. |
| `concurrentInvoke` | Two threads on the shared interpreter get their own results. |
| `usbSameKeySharesModel` | Sharing on a real USB Coral; skips cleanly without one. |
| `usbRestart` | Release and reacquire on a real USB Coral; skips cleanly without one. |

The existing negative custom-property tests now skip when a USB device is
available, because `device_type:usb` is no longer guaranteed to fail there.
Only the USB cases need hardware; the lifecycle and concurrency cases use
`device_type:dummy`.

## Upstreaming notes

- Keep the change in `ext/nnstreamer/tensor_filter/tensor_filter_edgetpu.cc`.
- Follow the existing TFLite subplugin's shared-model lifecycle instead of
  inventing a new registry.
- Keep the public property name and semantics unchanged.
- Add a short documentation note wherever shared-model support is described.
- Preserve the file's LGPL-2.1-only license header.
- Keep the patch focused; do not mix in unrelated EdgeTPU refactors.
- Mention the TFLite subplugin as the existing precedent in the PR
  description.
- Be ready for maintainers to prefer a shared EdgeTPU/TFLite helper refactor;
  the behavior and tests matter more than the exact internal structure.

## Build and test the branch

On the machine that carries the local branch:

```bash
git format-patch -1 bc02a65d
```

On a clean NNStreamer checkout, apply the patch and build:

```bash
git am 0001-Filter-EdgeTPU-Implement-shared-tensor-filter-key.patch
meson setup build -Denable-edgetpu=true -Dprefix=/usr
ninja -C build
meson test -C build unittest_edgetpu unittest_filter_shared_model unittest_filter_common
sudo ninja -C build install
sudo ldconfig
```

`libtensorflow-lite-dev` on Ubuntu may not ship a `tensorflow-lite.pc`.
`tools/docker/EdgeTpuBuild/Dockerfile` creates one; do the same if
`meson setup` cannot find TensorFlow Lite. The Docker image is also the
reproducible build and format-check environment:

```bash
docker build -t nnstreamer-edgetpu-build tools/docker/EdgeTpuBuild
docker run --rm -it \
  --user "$(id -u):$(id -g)" \
  --group-add "$(getent group plugdev | cut -d: -f3)" \
  -e HOME=/tmp -v "$PWD:/work" -w /work \
  nnstreamer-edgetpu-build bash
```

Add `--privileged -v /dev/bus/usb:/dev/bus/usb` when the container needs the
Coral. Do not push to the upstream `nnstreamer` remote; push to a fork only
when explicitly asked.

## Pull request draft

Title:

```text
[Filter/EdgeTPU] Implement shared-tensor-filter-key
```

Body:

```text
The shared-tensor-filter-key property already exists for every tensor_filter
subplugin. The TensorFlow Lite subplugin implements the shared-model lifecycle,
but the EdgeTPU subplugin opens a device and builds an interpreter per
instance.

Make the EdgeTPU subplugin use the shared-model helpers. The shared object owns
the loaded model, the EdgeTPU context, and the interpreter. Invocations are
serialized through a mutex because a TensorFlow Lite interpreter is stateful.
The last instance releases the shared object.

Instances with a different model path or device type fall back to a private
model and log a warning instead of sharing the wrong model. The private-model
path and device_type=dummy are unchanged.

Tests cover lifecycle, restart, concurrent invocation, model/device mismatch,
and the USB Coral sharing and restart cases. They skip cleanly when no device
is present. The patch also adds tools/docker/EdgeTpuBuild for a reproducible
build and test environment.

Self evaluation:
1. Build test: Passed
2. Run test: Passed
```

## Pharus integration

The patch is carried on NNStreamer branch
`feature/edgetpu-shared-tensor-filter-key`, commit `bc02a65d` based on
`526d59de`. The target has NNStreamer 2.7.2 built from this branch and
installed under `/usr`, so `gst-inspect-1.0 tensor_filter` reports 2.7.2 with
the shared-key property.

The Pharus tests cover two pipelines sharing a key on the CPU and Coral, real
RTSP loopback sources, reconnect numbering, and the contention and sustained
runs in [Spike 0001](../spikes/0001-shared-inference-on-usb-coral.md). Keep
the D5b single-pipeline fallback working until the change is merged and
packaged. Once it is upstream, remove the local patch and update
[ADR 0001](../adr/0001-one-pipeline-per-camera.md).

## Decision tree

1. If the Spike 0001 no-key control shows that independent EdgeTPU filters
   already share the device/context safely, D5 can be accepted without this
   patch. Model duplication is a measured cost.
2. If independent filters cannot share the device, apply this patch and test
   D5 with the patched subplugin.
3. If the patch is not available or not acceptable for the target, use the
   D5b single-pipeline fallback.
