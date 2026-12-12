# Upstream Contribution: `shared-tensor-filter-key` for the EdgeTPU Subplugin

- Status: Implemented on the local feature branch; upstream submission pending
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

Add tests to the NNStreamer test suite, not only to Pharus:

1. Two EdgeTPU filters with the same key and model share one model
   representation.
2. Two filters with the same key but different models do not share and log a
   warning.
3. Two filters with different device types do not share.
4. Stopping one pipeline does not invalidate the other pipeline's interpreter.
5. Stopping the last pipeline releases the shared model.
6. Concurrent invocations from two pipelines return correct, non-crossed
   results.
7. A pipeline restart does not leak model references or deadlock.
8. `device_type=dummy` still works, with or without a key.

The tests should run on the target with a real USB Coral for at least the
sharing and restart cases. The remaining lifecycle tests can use the dummy
path where possible.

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

## Pharus integration

The patch is carried on NNStreamer branch
`feature/edgetpu-shared-tensor-filter-key`, commit `bc02a65d` based on
`526d59de`. Build NNStreamer from source and install the resulting subplugin
and decoder libraries on the target.

The Pharus tests cover two pipelines sharing a key on the CPU and Coral, real
RTSP loopback sources, and reconnect numbering. Keep the D5b single-pipeline
fallback working until the change is merged and packaged. Once it is upstream,
remove the local patch and update
[ADR 0001](../adr/0001-one-pipeline-per-camera.md).

## Decision tree

1. If the Spike 0001 no-key control shows that independent EdgeTPU filters
   already share the device/context safely, D5 can be accepted without this
   patch. Model duplication is a measured cost.
2. If independent filters cannot share the device, apply this patch and test
   D5 with the patched subplugin.
3. If the patch is not available or not acceptable for the target, use the
   D5b single-pipeline fallback.
