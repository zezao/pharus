# Demo assets

The repository does not commit models or videos. They are large and their
licenses vary. Put local assets in `models/` and `videos/`; both directories
are ignored by Git.

The README's `docs/images/demo.gif` is a short recording of Pharus running on a
public-domain traffic clip: [Bangkok Traffic During Enduring Partners 26
(1009429)](https://commons.wikimedia.org/wiki/File:Bangkok_Traffic_During_Enduring_Partners_26_(1009429).webm)
from Wikimedia Commons. The clip is public domain; the source video itself is
not committed.

## Videos

The example configs use short H.264 MP4 clips with people or vehicles:

```text
videos/crowded_city.mp4
videos/pedestrians.mp4
videos/town_center_clip.mp4
videos/traffic1.mp4
```

Any short clip works. Use the camera's sub-stream size for real cameras, and
keep `width` and `height` at the clip's aspect ratio so the boxes match the
saved frame. Record the source and license of every clip you redistribute.
Only commit footage you own or that is licensed for redistribution (for
example CC0 or public domain).

For a pipeline smoke test without real footage, generate a synthetic clip:

```bash
gst-launch-1.0 -e videotestsrc num-buffers=300 \
  ! video/x-raw,width=640,height=360,framerate=30/1 \
  ! x264enc ! mp4mux ! filesink location=videos/synthetic.mp4
```

A pattern clip exercises decode, scaling, JPEG output, and RTSP loopback, but
it will not produce meaningful detections.

## Models and labels

### CPU backend

```text
models/ssd_mobilenet_v1_coco_quant_postprocess.tflite
```

This is the plain TFLite model. An `*_edgetpu.tflite` model cannot run on the
CPU backend.

### Coral EdgeTPU backend

```text
models/ssd_mobilenet_v2_coco_quant_postprocess_edgetpu.tflite
models/yolov5s-int8-96_edgetpu.tflite
```

Both are EdgeTPU-compiled. Pharus reads the input size, output tensor count,
output type, and quantization parameters from the TFLite file. YOLOv5 also
needs the `yolov5` decoder mode, which Pharus infers.

### Labels

```text
models/coco_labels.txt
```

The file must have one label per line in the model's class order. For the COCO
models, use an 80-line COCO label list. If you cloned NNStreamer, the test tree
has one:

```bash
cp /path/to/nnstreamer/tests/nnstreamer_decoder_boundingbox/coco-80.txt \
  models/coco_labels.txt
```

The SSD postprocess decoder uses the labels for the box captions. YOLOv5 uses
the same list with its own decoder.

## Expected layout

```text
models/
  coco_labels.txt
  ssd_mobilenet_v1_coco_quant_postprocess.tflite
  ssd_mobilenet_v2_coco_quant_postprocess_edgetpu.tflite
  yolov5s-int8-96_edgetpu.tflite
videos/
  crowded_city.mp4
  pedestrians.mp4
  town_center_clip.mp4
detections/          # created by Pharus, ignored by Git
```

The examples in `config/` use these names. Copy an example to
`config/pharus.toml` (or use it directly) and edit the paths if your files
differ. The setup guide has the full workflow:
[`docs/setup.md`](../docs/setup.md).

CI does not need your local media. `scripts/prepare-test-assets` downloads the
public CPU model and generates small synthetic MP4 clips, then GitHub Actions
caches them for the integration tests.
