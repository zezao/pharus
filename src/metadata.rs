use std::collections::{HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use serde::Serialize;

use crate::config::CameraConfig;
use crate::events::{DaemonEvent, EventPublisher};
use crate::model::ResolvedDetector;
use crate::pipeline::{format_utc_timestamp, metadata_sidecar_path, unix_time_ns, PipelineRunner};
use crate::stats::DetectionTotals;
use crate::tracking::{ObjectTracker, TrackEndReason, TrackEvent, TrackingTotals};

const MAX_QUEUED_FRAMES: usize = 256;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoxMetadata {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NormalizedBox {
    pub xmin: f32,
    pub ymin: f32,
    pub xmax: f32,
    pub ymax: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Detection {
    pub label: String,
    pub class_id: u32,
    pub score: f32,
    #[serde(rename = "box")]
    pub box_: BoxMetadata,
    pub normalized_box: NormalizedBox,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameMetadata {
    pub camera_id: String,
    pub filename: String,
    pub timestamp: String,
    pub timestamp_unix_ns: u64,
    pub width: u32,
    pub height: u32,
    pub detections: Vec<Detection>,
}

impl FrameMetadata {
    pub fn new(
        camera_id: impl Into<String>,
        jpeg_path: &Path,
        time: SystemTime,
        width: u32,
        height: u32,
        detections: Vec<Detection>,
    ) -> Self {
        let filename = jpeg_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        Self {
            camera_id: camera_id.into(),
            filename,
            timestamp: format_utc_timestamp(time),
            timestamp_unix_ns: unix_time_ns(time),
            width,
            height,
            detections,
        }
    }
}

pub fn write_metadata_sidecar(jpeg_path: &Path, metadata: &FrameMetadata) -> Result<PathBuf> {
    let sidecar = metadata_sidecar_path(jpeg_path);
    let mut bytes =
        serde_json::to_vec_pretty(metadata).context("cannot serialize frame metadata as JSON")?;
    bytes.push(b'\n');
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&sidecar)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            bail!("metadata sidecar already exists: {}", sidecar.display())
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot create {}", sidecar.display()))
        }
    };
    let write_result = file.write_all(&bytes).and_then(|_| file.sync_all());
    if let Err(error) = write_result {
        drop(file);
        let _ = fs::remove_file(&sidecar);
        return Err(error).with_context(|| format!("cannot write {}", sidecar.display()));
    }
    Ok(sidecar)
}

#[derive(Debug, Clone)]
struct DecodedFrame {
    pts_ns: u64,
    detections: Vec<Detection>,
}

#[derive(Debug, Default)]
pub struct DetectionQueue {
    frames: VecDeque<DecodedFrame>,
    max_frames: usize,
}

impl DetectionQueue {
    pub fn new(max_frames: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            max_frames,
        }
    }

    pub fn push(&mut self, pts_ns: u64, detections: Vec<Detection>) {
        if self.max_frames == 0 {
            return;
        }
        while self.frames.len() >= self.max_frames {
            self.frames.pop_front();
        }
        self.frames.push_back(DecodedFrame { pts_ns, detections });
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }

    pub fn take_for_pts(&mut self, pts_ns: u64) -> Option<Vec<Detection>> {
        if self.frames.is_empty() {
            return None;
        }
        let index = self
            .frames
            .iter()
            .position(|frame| frame.pts_ns == pts_ns)
            .unwrap_or_else(|| {
                self.frames
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, frame)| frame.pts_ns.abs_diff(pts_ns))
                    .map(|(index, _)| index)
                    .unwrap_or(0)
            });
        let frame = self.frames.remove(index)?;
        self.frames.drain(..index);
        Some(frame.detections)
    }
}

#[derive(Debug, Clone)]
enum DecoderMode {
    Ssd {
        order: [u32; 4],
        threshold: f32,
    },
    Yolo {
        class_offset: usize,
        has_objectness: bool,
        scaled_output: bool,
        confidence_threshold: f32,
        iou_threshold: f32,
    },
    YoloV10 {
        confidence_threshold: f32,
    },
}

#[derive(Debug, Clone)]
pub struct MetadataDecoder {
    mode: DecoderMode,
    labels: Vec<String>,
    input_width: u32,
    input_height: u32,
    output_width: u32,
    output_height: u32,
}

pub fn supports_detection_decoder(detector: &ResolvedDetector) -> bool {
    matches!(
        detector.decoder_mode.as_str(),
        "mobilenet-ssd-postprocess" | "yolov5" | "yolov8" | "yolov10"
    )
}

pub fn requires_detection_filter(detector: &ResolvedDetector) -> bool {
    !detector.gate && supports_detection_decoder(detector)
}

fn validate_detector_decoder_for(detector: &ResolvedDetector, feature: &str) -> Result<()> {
    if supports_detection_decoder(detector) {
        Ok(())
    } else {
        bail!(
            "{feature} does not support detector.decoder_mode {:?}; \
             supported modes are mobilenet-ssd-postprocess, yolov5, yolov8, and yolov10",
            detector.decoder_mode
        )
    }
}

pub fn validate_metadata_detector(detector: &ResolvedDetector) -> Result<()> {
    validate_detector_decoder_for(detector, "output.metadata")
}

pub fn validate_label_filter_detector(detector: &ResolvedDetector) -> Result<()> {
    validate_detector_decoder_for(detector, "output.label_filter")
}

pub fn validate_index_detector(detector: &ResolvedDetector) -> Result<()> {
    validate_detector_decoder_for(detector, "index.enabled")
}

pub fn validate_tracking_detector(detector: &ResolvedDetector) -> Result<()> {
    validate_detector_decoder_for(detector, "tracking.enabled")
}

#[derive(Debug, Clone)]
pub struct LabelFilter {
    allowed_class_ids: HashSet<u32>,
    allowed_labels: Vec<String>,
}

impl LabelFilter {
    pub fn resolve(detector: &ResolvedDetector, names: &[String]) -> Result<Option<Self>> {
        if names.is_empty() {
            return Ok(None);
        }
        validate_label_filter_detector(detector)?;
        let labels = load_labels(&detector.labels)?;
        let mut allowed_class_ids = HashSet::new();
        let mut allowed_labels = Vec::new();
        for name in names {
            if name.trim().is_empty() {
                bail!("output.label_filter entries must not be empty");
            }
            let mut found = false;
            for (index, label) in labels.iter().enumerate() {
                if label == name {
                    allowed_class_ids.insert(index as u32);
                    found = true;
                }
            }
            if !found {
                bail!(
                    "output.label_filter label {:?} is not in {}",
                    name,
                    detector.labels.display()
                );
            }
            if !allowed_labels.contains(name) {
                allowed_labels.push(name.clone());
            }
        }
        Ok(Some(Self {
            allowed_class_ids,
            allowed_labels,
        }))
    }

    pub fn matches(&self, detections: &[Detection]) -> bool {
        detections
            .iter()
            .any(|detection| self.allowed_class_ids.contains(&detection.class_id))
    }

    pub fn allows_class(&self, class_id: u32) -> bool {
        self.allowed_class_ids.contains(&class_id)
    }

    pub fn allowed_labels(&self) -> &[String] {
        &self.allowed_labels
    }
}

impl MetadataDecoder {
    pub fn new(detector: &ResolvedDetector, camera: &CameraConfig) -> Result<Self> {
        validate_metadata_detector(detector)?;
        let labels = load_labels(&detector.labels)?;
        Self::with_labels(detector, camera, labels)
    }

    pub fn with_labels(
        detector: &ResolvedDetector,
        camera: &CameraConfig,
        labels: Vec<String>,
    ) -> Result<Self> {
        let mode = match detector.decoder_mode.as_str() {
            "mobilenet-ssd-postprocess" => {
                let (order, threshold) = parse_ssd_option3(
                    &detector.decoder_option3,
                    detector.output_order,
                    detector.score_threshold,
                )?;
                DecoderMode::Ssd { order, threshold }
            }
            "yolov5" | "yolov8" => {
                let (scaled_output, confidence_threshold, iou_threshold) =
                    parse_yolo_option3(&detector.decoder_option3, detector.score_threshold);
                DecoderMode::Yolo {
                    class_offset: if detector.decoder_mode == "yolov5" {
                        5
                    } else {
                        4
                    },
                    has_objectness: detector.decoder_mode == "yolov5",
                    scaled_output,
                    confidence_threshold,
                    iou_threshold,
                }
            }
            "yolov10" => {
                let confidence_threshold =
                    parse_yolov10_threshold(&detector.decoder_option3, detector.score_threshold);
                DecoderMode::YoloV10 {
                    confidence_threshold,
                }
            }
            other => bail!("unsupported metadata decoder mode {other:?}"),
        };
        Ok(Self {
            mode,
            labels,
            input_width: detector.input_width,
            input_height: detector.input_height,
            output_width: camera.width,
            output_height: camera.height,
        })
    }

    pub fn decode_tensors(&self, tensors: &[Vec<f32>]) -> Result<Vec<Detection>> {
        match &self.mode {
            DecoderMode::Ssd { order, threshold } => self.decode_ssd(tensors, *order, *threshold),
            DecoderMode::Yolo {
                class_offset,
                has_objectness,
                scaled_output,
                confidence_threshold,
                iou_threshold,
            } => {
                let data = tensors
                    .first()
                    .context("the YOLO detector produced no tensor")?;
                self.decode_yolo(
                    data,
                    *class_offset,
                    *has_objectness,
                    *scaled_output,
                    *confidence_threshold,
                    *iou_threshold,
                )
            }
            DecoderMode::YoloV10 {
                confidence_threshold,
            } => {
                let data = tensors
                    .first()
                    .context("the YOLOv10 detector produced no tensor")?;
                self.decode_yolov10(data, *confidence_threshold)
            }
        }
    }

    fn decode_ssd(
        &self,
        tensors: &[Vec<f32>],
        order: [u32; 4],
        threshold: f32,
    ) -> Result<Vec<Detection>> {
        let index = |slot: usize| -> Result<usize> {
            usize::try_from(order[slot])
                .ok()
                .filter(|&value| value < tensors.len())
                .with_context(|| {
                    format!(
                        "SSD metadata tensor index {} is out of range for {} tensor(s)",
                        order[slot],
                        tensors.len()
                    )
                })
        };
        let locations = &tensors[index(0)?];
        let classes = &tensors[index(1)?];
        let scores = &tensors[index(2)?];
        let counts = &tensors[index(3)?];

        let max_detections = (locations.len() / 4).min(classes.len()).min(scores.len());
        let declared = counts.first().copied().unwrap_or(0.0);
        let count = if declared.is_finite() && declared > 0.0 {
            (declared as usize).min(max_detections)
        } else {
            0
        };

        let mut detections = Vec::new();
        for detection_index in 0..count {
            let score = scores[detection_index];
            if !score.is_finite() || score < threshold {
                continue;
            }
            let raw_class = classes[detection_index];
            if !raw_class.is_finite() || raw_class < 0.0 {
                continue;
            }
            let class_id = raw_class as u32;
            let base = detection_index * 4;
            let x1 = locations[base + 1].clamp(0.0, 1.0);
            let y1 = locations[base].clamp(0.0, 1.0);
            let x2 = locations[base + 3].clamp(0.0, 1.0);
            let y2 = locations[base + 2].clamp(0.0, 1.0);
            if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                continue;
            }
            let input_width = self.input_width as f32;
            let input_height = self.input_height as f32;
            let object_x = (x1 * input_width) as i64;
            let object_y = (y1 * input_height) as i64;
            let object_width = ((x2 - x1) * input_width).max(0.0) as i64;
            let object_height = ((y2 - y1) * input_height).max(0.0) as i64;
            detections.push(self.make_detection(
                class_id,
                round_score(score),
                InputBox {
                    x: object_x,
                    y: object_y,
                    width: object_width,
                    height: object_height,
                },
                NormalizedBox {
                    xmin: x1,
                    ymin: y1,
                    xmax: x2,
                    ymax: y2,
                },
            ));
        }
        Ok(detections)
    }

    fn decode_yolo(
        &self,
        data: &[f32],
        class_offset: usize,
        has_objectness: bool,
        scaled_output: bool,
        confidence_threshold: f32,
        iou_threshold: f32,
    ) -> Result<Vec<Detection>> {
        let columns = self.labels.len() + class_offset;
        if columns == 0 || data.len() < columns || !data.len().is_multiple_of(columns) {
            bail!(
                "YOLO metadata tensor has {} values, which does not fit {} labels and {} box fields",
                data.len(),
                self.labels.len(),
                class_offset
            );
        }
        let boxes = data.len() / columns;
        let mut detections = Vec::new();
        for box_index in 0..boxes {
            let row = &data[box_index * columns..(box_index + 1) * columns];
            let mut best_score = f32::NEG_INFINITY;
            let mut best_class = 0usize;
            for class_index in 0..self.labels.len() {
                let score = row[class_offset + class_index];
                if score > best_score {
                    best_score = score;
                    best_class = class_index;
                }
            }
            let probability = if has_objectness {
                best_score * row[4]
            } else {
                best_score
            };
            if !probability.is_finite() || probability <= confidence_threshold {
                continue;
            }
            let mut cx = row[0];
            let mut cy = row[1];
            let mut width = row[2];
            let mut height = row[3];
            if !cx.is_finite() || !cy.is_finite() || !width.is_finite() || !height.is_finite() {
                continue;
            }
            if !scaled_output {
                cx *= self.input_width as f32;
                cy *= self.input_height as f32;
                width *= self.input_width as f32;
                height *= self.input_height as f32;
            }
            let object_x = (cx - width / 2.0).max(0.0) as i64;
            let object_y = (cy - height / 2.0).max(0.0) as i64;
            let object_width = width.min(self.input_width as f32).max(0.0) as i64;
            let object_height = height.min(self.input_height as f32).max(0.0) as i64;
            let normalized = NormalizedBox {
                xmin: (object_x as f32 / self.input_width as f32).clamp(0.0, 1.0),
                ymin: (object_y as f32 / self.input_height as f32).clamp(0.0, 1.0),
                xmax: ((object_x + object_width) as f32 / self.input_width as f32).clamp(0.0, 1.0),
                ymax: ((object_y + object_height) as f32 / self.input_height as f32)
                    .clamp(0.0, 1.0),
            };
            detections.push(self.make_detection(
                best_class as u32,
                round_score(probability),
                InputBox {
                    x: object_x,
                    y: object_y,
                    width: object_width,
                    height: object_height,
                },
                normalized,
            ));
        }
        nms(&mut detections, iou_threshold);
        Ok(detections)
    }

    fn decode_yolov10(&self, data: &[f32], confidence_threshold: f32) -> Result<Vec<Detection>> {
        if !data.len().is_multiple_of(6) {
            bail!(
                "YOLOv10 metadata tensor has {} values, which is not a multiple of 6",
                data.len()
            );
        }
        let mut detections = Vec::new();
        for row in data.as_chunks::<6>().0 {
            let score = row[4];
            if !score.is_finite() || score < confidence_threshold {
                continue;
            }
            let class_raw = row[5];
            if !class_raw.is_finite() || class_raw < 0.0 {
                continue;
            }
            let x1 = row[0].clamp(0.0, 1.0);
            let y1 = row[1].clamp(0.0, 1.0);
            let x2 = row[2].clamp(0.0, 1.0);
            let y2 = row[3].clamp(0.0, 1.0);
            let object_x = (x1 * self.input_width as f32) as i64;
            let object_y = (y1 * self.input_height as f32) as i64;
            let object_width = ((x2 - x1) * self.input_width as f32).max(0.0) as i64;
            let object_height = ((y2 - y1) * self.input_height as f32).max(0.0) as i64;
            detections.push(self.make_detection(
                class_raw as u32,
                round_score(score),
                InputBox {
                    x: object_x,
                    y: object_y,
                    width: object_width,
                    height: object_height,
                },
                NormalizedBox {
                    xmin: x1,
                    ymin: y1,
                    xmax: x2,
                    ymax: y2,
                },
            ));
        }
        Ok(detections)
    }

    fn make_detection(
        &self,
        class_id: u32,
        score: f32,
        object: InputBox,
        normalized_box: NormalizedBox,
    ) -> Detection {
        let input_width = self.input_width as i64;
        let input_height = self.input_height as i64;
        let output_width = self.output_width as i64;
        let output_height = self.output_height as i64;
        let left = (output_width * object.x) / input_width;
        let right = (output_width * (object.x + object.width)) / input_width;
        let top = (output_height * object.y) / input_height;
        let bottom = (output_height * (object.y + object.height)) / input_height;
        let left = left.clamp(0, output_width) as u32;
        let right = right.clamp(0, output_width) as u32;
        let top = top.clamp(0, output_height) as u32;
        let bottom = bottom.clamp(0, output_height) as u32;
        let label = self
            .labels
            .get(class_id as usize)
            .cloned()
            .unwrap_or_else(|| class_id.to_string());
        Detection {
            label,
            class_id,
            score,
            box_: BoxMetadata {
                x: left,
                y: top,
                width: right.saturating_sub(left),
                height: bottom.saturating_sub(top),
            },
            normalized_box,
        }
    }
}

struct InputBox {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

fn load_labels(path: &Path) -> Result<Vec<String>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("cannot read labels {}", path.display()))?;
    let labels: Vec<String> = text.lines().map(str::to_string).collect();
    if labels.is_empty() {
        bail!("the labels file {} has no labels", path.display());
    }
    Ok(labels)
}

fn parse_ssd_option3(
    option3: &str,
    fallback_order: Option<[u32; 4]>,
    fallback_threshold: f32,
) -> Result<([u32; 4], f32)> {
    let (mapping, threshold) = option3
        .rsplit_once(',')
        .context("mobilenet-ssd-postprocess option3 has no threshold")?;
    let parts: Vec<&str> = mapping.split(':').collect();
    if parts.len() != 4 {
        bail!("mobilenet-ssd-postprocess option3 must contain four tensor indexes");
    }
    let mut order = fallback_order.unwrap_or([0, 1, 2, 3]);
    for (slot, part) in order.iter_mut().zip(parts) {
        *slot = part
            .trim()
            .parse()
            .with_context(|| format!("invalid SSD metadata tensor index {part:?}"))?;
    }
    let percent: i32 = threshold
        .trim()
        .parse()
        .with_context(|| format!("invalid SSD metadata threshold {threshold:?}"))?;
    let threshold = if (0..=100).contains(&percent) {
        percent as f32 / 100.0
    } else {
        fallback_threshold
    };
    Ok((order, threshold))
}

fn parse_yolo_option3(option3: &str, fallback_threshold: f32) -> (bool, f32, f32) {
    let parts: Vec<&str> = option3.split(':').collect();
    let scaled = parts
        .first()
        .and_then(|value| value.trim().parse::<i32>().ok())
        .map(|value| value != 0)
        .unwrap_or(false);
    let confidence = parts
        .get(1)
        .and_then(|value| value.trim().parse::<f32>().ok())
        .unwrap_or(fallback_threshold);
    let iou = parts
        .get(2)
        .and_then(|value| value.trim().parse::<f32>().ok())
        .unwrap_or(0.45);
    (scaled, confidence, iou)
}

fn parse_yolov10_threshold(option3: &str, fallback_threshold: f32) -> f32 {
    let parts: Vec<&str> = option3.split(':').collect();
    parts
        .get(1)
        .and_then(|value| value.trim().parse::<f32>().ok())
        .unwrap_or(fallback_threshold)
}

fn round_score(score: f32) -> f32 {
    (score * 1_000_000.0).round() / 1_000_000.0
}

fn nms(detections: &mut Vec<Detection>, iou_threshold: f32) {
    if detections.len() < 2 {
        return;
    }
    detections.sort_by(|left, right| right.score.total_cmp(&left.score));
    let mut valid = vec![true; detections.len()];
    for i in 0..detections.len() {
        if !valid[i] {
            continue;
        }
        for j in (i + 1)..detections.len() {
            if !valid[j] {
                continue;
            }
            if box_iou(detections[i].box_.clone(), detections[j].box_.clone()) > iou_threshold {
                valid[j] = false;
            }
        }
    }
    let mut index = 0;
    detections.retain(|_| {
        let keep = valid[index];
        index += 1;
        keep
    });
}

fn box_iou(a: BoxMetadata, b: BoxMetadata) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    let width = (x2.saturating_sub(x1) + 1) as f32;
    let height = (y2.saturating_sub(y1) + 1) as f32;
    let intersection = width * height;
    let area_a = (a.width as f32) * (a.height as f32);
    let area_b = (b.width as f32) * (b.height as f32);
    let union = area_a + area_b - intersection;
    if union > 0.0 {
        (intersection / union).max(0.0)
    } else {
        0.0
    }
}

pub struct MetadataCollector {
    decoder: MetadataDecoder,
    queue: DetectionQueue,
    sink: AppSink,
    camera_id: String,
    decode_failed: bool,
    decoded_frames: u64,
    total_detections: u64,
    tracker: Option<ObjectTracker>,
    events: Option<EventPublisher>,
}

impl MetadataCollector {
    pub fn new(
        runner: &PipelineRunner,
        detector: &ResolvedDetector,
        camera: &CameraConfig,
    ) -> Result<Self> {
        let element = runner
            .pipeline()
            .by_name("metadata_sink")
            .context("the metadata sink is missing from the pipeline")?;
        let sink = element
            .downcast::<AppSink>()
            .map_err(|_| anyhow::anyhow!("metadata_sink is not an appsink element"))?;
        let decoder = MetadataDecoder::new(detector, camera)?;
        Ok(Self {
            decoder,
            queue: DetectionQueue::new(MAX_QUEUED_FRAMES),
            sink,
            camera_id: camera.id.clone(),
            decode_failed: false,
            decoded_frames: 0,
            total_detections: 0,
            tracker: None,
            events: None,
        })
    }

    pub fn attach_tracking(&mut self, tracker: ObjectTracker, events: Option<EventPublisher>) {
        self.tracker = Some(tracker);
        self.events = events;
    }

    pub fn take_tracker(&mut self) -> Option<ObjectTracker> {
        self.tracker.take()
    }

    pub fn tracking_totals(&self) -> Option<TrackingTotals> {
        self.tracker.as_ref().map(ObjectTracker::totals)
    }

    pub fn finish_tracking(&mut self, reason: TrackEndReason) {
        let Some(tracker) = self.tracker.as_mut() else {
            return;
        };
        let events = tracker.finish(reason);
        for event in events {
            emit_track_event(self.events.as_ref(), &self.camera_id, event);
        }
    }

    pub fn clear(&mut self) {
        self.queue.clear();
        while self.sink.try_pull_sample(gst::ClockTime::ZERO).is_some() {}
    }

    pub fn drain_available(&mut self) {
        while let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::ZERO) {
            self.process_sample(&sample);
        }
    }

    pub fn totals(&self) -> DetectionTotals {
        DetectionTotals {
            frames: self.decoded_frames,
            detections: self.total_detections,
        }
    }

    fn process_sample(&mut self, sample: &gst::Sample) {
        match decode_sample(&self.decoder, sample) {
            Ok(Some((pts_ns, detections))) => {
                self.decoded_frames = self.decoded_frames.saturating_add(1);
                self.total_detections = self
                    .total_detections
                    .saturating_add(detections.len() as u64);
                if let Some(tracker) = self.tracker.as_mut() {
                    let result = tracker.observe_frame(pts_ns, &detections);
                    for event in result.events {
                        emit_track_event(self.events.as_ref(), &self.camera_id, event);
                    }
                }
                self.queue.push(pts_ns, detections);
            }
            Ok(None) => {}
            Err(error) => {
                if !self.decode_failed {
                    eprintln!(
                        "pharus[{}]: cannot decode detection metadata: {error:#}",
                        self.camera_id
                    );
                    self.decode_failed = true;
                }
            }
        }
    }

    pub fn take_for_pts(&mut self, pts_ns: u64) -> Option<Vec<Detection>> {
        self.drain_available();
        if let Some(detections) = self.queue.take_for_pts(pts_ns) {
            return Some(detections);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::from_mseconds(50)) else {
                continue;
            };
            self.process_sample(&sample);
            if let Some(detections) = self.queue.take_for_pts(pts_ns) {
                return Some(detections);
            }
        }
        None
    }
}

fn emit_track_event(events: Option<&EventPublisher>, camera_id: &str, event: TrackEvent) {
    if let Some(events) = events {
        let _ = events.try_send(DaemonEvent::TrackLifecycle {
            camera_id: camera_id.to_string(),
            event,
        });
    }
}

fn decode_sample(
    decoder: &MetadataDecoder,
    sample: &gst::Sample,
) -> Result<Option<(u64, Vec<Detection>)>> {
    let Some(buffer) = sample.buffer() else {
        return Ok(None);
    };
    let Some(pts) = buffer.pts() else {
        return Ok(None);
    };
    let caps = sample.caps().context("the metadata sample has no caps")?;
    let tensors = extract_tensor_values(caps, buffer)?;
    let detections = decoder.decode_tensors(&tensors)?;
    Ok(Some((pts.nseconds(), detections)))
}

fn extract_tensor_values(caps: &gst::CapsRef, buffer: &gst::BufferRef) -> Result<Vec<Vec<f32>>> {
    let structure = caps
        .structure(0)
        .context("the metadata caps have no structure")?;
    match structure.name().as_str() {
        "other/tensor" => {
            let tensor_type = structure
                .get::<String>("type")
                .unwrap_or_else(|_| "float32".to_string());
            if buffer.n_memory() == 0 {
                bail!("the metadata buffer has no memory");
            }
            let memory = buffer.peek_memory(0);
            let map = memory
                .map_readable()
                .map_err(|_| anyhow::anyhow!("cannot map tensor memory"))?;
            Ok(vec![convert_bytes(map.as_slice(), &tensor_type, 0)?])
        }
        "other/tensors" => {
            let format = structure
                .get::<String>("format")
                .unwrap_or_else(|_| "static".to_string());
            if format.eq_ignore_ascii_case("flexible") {
                return extract_flexible_tensors(buffer);
            }
            let types = structure
                .get::<String>("types")
                .unwrap_or_else(|_| "float32".to_string());
            let types: Vec<&str> = types.split(',').map(str::trim).collect();
            let mut tensors = Vec::with_capacity(buffer.n_memory());
            for index in 0..buffer.n_memory() {
                let tensor_type = types.get(index).copied().unwrap_or("float32");
                let memory = buffer.peek_memory(index);
                let map = memory
                    .map_readable()
                    .map_err(|_| anyhow::anyhow!("cannot map tensor memory {index}"))?;
                tensors.push(convert_bytes(map.as_slice(), tensor_type, 0)?);
            }
            Ok(tensors)
        }
        other => bail!("unexpected metadata caps {other:?}"),
    }
}

fn extract_flexible_tensors(buffer: &gst::BufferRef) -> Result<Vec<Vec<f32>>> {
    let mut tensors = Vec::new();
    for memory_index in 0..buffer.n_memory() {
        let memory = buffer.peek_memory(memory_index);
        let map = memory
            .map_readable()
            .map_err(|_| anyhow::anyhow!("cannot map flexible tensor memory {memory_index}"))?;
        let bytes = map.as_slice();
        let mut offset = 0usize;
        while offset < bytes.len() {
            let remaining = &bytes[offset..];
            if remaining.len() >= 128 {
                let magic = u32::from_ne_bytes(remaining[0..4].try_into().unwrap());
                if magic == 0xfeed_cced {
                    let type_code = u32::from_ne_bytes(remaining[8..12].try_into().unwrap());
                    let mut count = 1usize;
                    for dim_index in 0..16 {
                        let start = 12 + dim_index * 4;
                        let dim =
                            u32::from_ne_bytes(remaining[start..start + 4].try_into().unwrap())
                                as usize;
                        if dim == 0 {
                            break;
                        }
                        count = count
                            .checked_mul(dim)
                            .context("flexible tensor element count overflow")?;
                    }
                    let tensor_type = tensor_type_from_code(type_code)?;
                    let element_size = tensor_element_size(tensor_type)?;
                    let data_start = offset + 128;
                    let data_len = count
                        .checked_mul(element_size)
                        .context("flexible tensor data size overflow")?;
                    let end = data_start
                        .checked_add(data_len)
                        .context("flexible tensor offset overflow")?;
                    let data = bytes
                        .get(data_start..end)
                        .context("flexible tensor payload is truncated")?;
                    tensors.push(convert_bytes(data, tensor_type, 0)?);
                    offset = end;
                    continue;
                }
            }
            bail!("flexible tensor memory has no valid NNStreamer header");
        }
    }
    Ok(tensors)
}

fn tensor_type_from_code(code: u32) -> Result<&'static str> {
    match code {
        0 => Ok("int32"),
        1 => Ok("uint32"),
        2 => Ok("int16"),
        3 => Ok("uint16"),
        4 => Ok("int8"),
        5 => Ok("uint8"),
        6 => Ok("float64"),
        7 => Ok("float32"),
        8 => Ok("int64"),
        9 => Ok("uint64"),
        10 => Ok("float16"),
        other => bail!("unknown NNStreamer tensor type code {other}"),
    }
}

fn tensor_element_size(tensor_type: &str) -> Result<usize> {
    match tensor_type.trim().to_ascii_lowercase().as_str() {
        "float32" | "float" | "int32" | "uint32" => Ok(4),
        "float64" | "int64" | "uint64" => Ok(8),
        "int16" | "uint16" | "float16" => Ok(2),
        "int8" | "uint8" => Ok(1),
        other => bail!("unsupported metadata tensor type {other:?}"),
    }
}

fn convert_bytes(bytes: &[u8], tensor_type: &str, offset: usize) -> Result<Vec<f32>> {
    let data = bytes
        .get(offset..)
        .context("tensor memory offset is out of range")?;
    let normalized = tensor_type.trim().to_ascii_lowercase().replace('-', "");
    let values = match normalized.as_str() {
        "float32" | "float" => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_ne_bytes(*chunk))
            .collect(),
        "float64" => data
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| f64::from_ne_bytes(*chunk) as f32)
            .collect(),
        "int32" => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| i32::from_ne_bytes(*chunk) as f32)
            .collect(),
        "uint32" => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_ne_bytes(*chunk) as f32)
            .collect(),
        "int16" => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| i16::from_ne_bytes(*chunk) as f32)
            .collect(),
        "uint16" => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_ne_bytes(*chunk) as f32)
            .collect(),
        "int8" => data.iter().map(|&value| value as i8 as f32).collect(),
        "uint8" => data.iter().map(|&value| value as f32).collect(),
        "int64" => data
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| i64::from_ne_bytes(*chunk) as f32)
            .collect(),
        "uint64" => data
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| u64::from_ne_bytes(*chunk) as f32)
            .collect(),
        other => bail!("unsupported metadata tensor type {other:?}"),
    };
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dequantization, TensorType};
    use std::path::PathBuf;

    fn detector(decoder_mode: &str, option3: &str, threshold: f32) -> ResolvedDetector {
        ResolvedDetector {
            framework: "tensorflow-lite".to_string(),
            custom: None,
            model: PathBuf::from("/tmp/model.tflite"),
            labels: PathBuf::from("/tmp/labels.txt"),
            shared_key: "pharus-test".to_string(),
            input_width: 300,
            input_height: 300,
            decoder_mode: decoder_mode.to_string(),
            output_order: (decoder_mode == "mobilenet-ssd-postprocess").then_some([0, 1, 2, 3]),
            output_tensors: if decoder_mode == "mobilenet-ssd-postprocess" {
                4
            } else {
                1
            },
            output_type: TensorType::Float32,
            dequantization: None::<Dequantization>,
            gate: decoder_mode == "mobilenet-ssd-postprocess",
            gate_score_tensor: (decoder_mode == "mobilenet-ssd-postprocess").then_some(2),
            score_threshold: threshold,
            decoder_option3: option3.to_string(),
        }
    }

    fn camera() -> CameraConfig {
        CameraConfig {
            id: "cam0".to_string(),
            uri: "file:///tmp/clip.mp4".to_string(),
            detect_fps: 2,
            width: 640,
            height: 360,
            loop_: false,
        }
    }

    fn labels() -> Vec<String> {
        vec!["person".to_string(), "car".to_string(), "dog".to_string()]
    }

    #[test]
    fn ssd_metadata_decodes_labels_scores_and_boxes_above_the_threshold() {
        let detector = detector("mobilenet-ssd-postprocess", "0:1:2:3,60", 0.6);
        let decoder = MetadataDecoder::with_labels(&detector, &camera(), labels()).unwrap();
        let locations = vec![
            0.1, 0.2, 0.5, 0.4, // ymin=0.1, xmin=0.2, ymax=0.5, xmax=0.4
            0.0, 0.0, 1.0, 1.0,
        ];
        let classes = vec![0.0, 1.0];
        let scores = vec![0.9, 0.5];
        let counts = vec![2.0];
        let detections = decoder
            .decode_tensors(&[locations, classes, scores, counts])
            .unwrap();
        assert_eq!(detections.len(), 1);
        let detection = &detections[0];
        assert_eq!(detection.label, "person");
        assert_eq!(detection.class_id, 0);
        assert!((detection.score - 0.9).abs() < 1e-6);
        assert_eq!(
            detection.box_,
            BoxMetadata {
                x: 128,
                y: 36,
                width: 128,
                height: 144
            }
        );
        assert!((detection.normalized_box.xmin - 0.2).abs() < 1e-6);
        assert!((detection.normalized_box.ymin - 0.1).abs() < 1e-6);
        assert!((detection.normalized_box.xmax - 0.4).abs() < 1e-6);
        assert!((detection.normalized_box.ymax - 0.5).abs() < 1e-6);
    }

    #[test]
    fn ssd_metadata_honors_output_order() {
        let mut detector = detector("mobilenet-ssd-postprocess", "3:2:1:0,60", 0.6);
        detector.output_order = Some([3, 2, 1, 0]);
        let decoder = MetadataDecoder::with_labels(&detector, &camera(), labels()).unwrap();
        let counts = vec![1.0];
        let scores = vec![0.8];
        let classes = vec![1.0];
        let locations = vec![0.0, 0.0, 1.0, 1.0];
        let detections = decoder
            .decode_tensors(&[counts, scores, classes, locations])
            .unwrap();
        assert_eq!(detections.len(), 1);
        assert_eq!(detections[0].label, "car");
        assert_eq!(
            detections[0].box_,
            BoxMetadata {
                x: 0,
                y: 0,
                width: 640,
                height: 360
            }
        );
    }

    #[test]
    fn yolo_metadata_decodes_and_applies_nms() {
        let detector = detector("yolov5", "0:0.25:0.45", 0.25);
        let decoder = MetadataDecoder::with_labels(&detector, &camera(), labels()).unwrap();
        let columns = labels().len() + 5;
        let mut data = vec![0.0f32; columns * 2];
        data[0..5].copy_from_slice(&[0.5, 0.5, 0.2, 0.4, 0.9]);
        data[5] = 0.2;
        data[6] = 0.8; // class 1 (car), prob 0.72
        let second = columns;
        data[second..second + 5].copy_from_slice(&[0.5, 0.5, 0.2, 0.4, 0.8]);
        data[second + 5] = 0.9; // same box, person, prob 0.72 -> suppressed by NMS
        let detections = decoder.decode_tensors(&[data]).unwrap();
        assert_eq!(detections.len(), 1);
        assert_eq!(detections[0].label, "car");
        assert!((detections[0].score - 0.72).abs() < 1e-6);
        assert_eq!(
            detections[0].box_,
            BoxMetadata {
                x: 256,
                y: 108,
                width: 128,
                height: 144
            }
        );
    }

    #[test]
    fn detection_queue_matches_exact_and_nearest_pts_and_evicts_old_frames() {
        let mut queue = DetectionQueue::new(2);
        queue.push(10, Vec::new());
        queue.push(20, Vec::new());
        queue.push(30, Vec::new());
        assert_eq!(queue.frames.len(), 2);
        assert_eq!(queue.frames.front().unwrap().pts_ns, 20);
        assert!(queue.take_for_pts(30).is_some());
        assert!(queue.frames.is_empty());

        let mut queue = DetectionQueue::new(4);
        queue.push(100, Vec::new());
        queue.push(200, Vec::new());
        assert!(queue.take_for_pts(190).is_some());
        assert!(queue.take_for_pts(100).is_none());
    }

    #[test]
    fn label_filter_resolves_labels_and_matches_detections() {
        let mut detector = detector("mobilenet-ssd-postprocess", "0:1:2:3,60", 0.6);
        let directory = tempfile::tempdir().unwrap();
        let labels_path = directory.path().join("labels.txt");
        fs::write(&labels_path, "person\ncar\nperson\ndog\n").unwrap();
        detector.labels = labels_path;
        let filter = LabelFilter::resolve(&detector, &["person".to_string()])
            .unwrap()
            .unwrap();
        assert_eq!(filter.allowed_labels(), ["person"]);
        assert!(filter.allows_class(0));
        assert!(filter.allows_class(2));
        assert!(!filter.allows_class(1));
        let detection = |class_id: u32| Detection {
            label: "x".to_string(),
            class_id,
            score: 0.9,
            box_: BoxMetadata {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            normalized_box: NormalizedBox {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 0.1,
                ymax: 0.1,
            },
        };
        assert!(!filter.matches(&[]));
        assert!(!filter.matches(&[detection(1)]));
        assert!(filter.matches(&[detection(1), detection(2)]));
        assert!(LabelFilter::resolve(&detector, &[]).unwrap().is_none());
    }

    #[test]
    fn label_filter_rejects_unknown_labels_and_decoder_modes() {
        let mut detector = detector("mobilenet-ssd-postprocess", "0:1:2:3,60", 0.6);
        let directory = tempfile::tempdir().unwrap();
        let labels_path = directory.path().join("labels.txt");
        fs::write(&labels_path, "person\ncar\n").unwrap();
        detector.labels = labels_path;
        let error = LabelFilter::resolve(&detector, &["bicycle".to_string()]).unwrap_err();
        assert!(error.to_string().contains("bicycle"), "{error:#}");

        detector.decoder_mode = "image_labeling".to_string();
        let error = LabelFilter::resolve(&detector, &["person".to_string()]).unwrap_err();
        assert!(
            error.to_string().contains("output.label_filter"),
            "{error:#}"
        );
    }

    #[test]
    fn index_validation_accepts_supported_decoders_and_rejects_others() {
        let mut detector = detector("mobilenet-ssd-postprocess", "0:1:2:3,60", 0.6);
        validate_index_detector(&detector).unwrap();
        detector.decoder_mode = "image_labeling".to_string();
        let error = validate_index_detector(&detector).unwrap_err();
        assert!(error.to_string().contains("index.enabled"), "{error:#}");
        assert!(
            error.to_string().contains("mobilenet-ssd-postprocess"),
            "{error:#}"
        );
    }

    #[test]
    fn tracking_validation_accepts_supported_decoders_and_rejects_others() {
        let mut detector = detector("mobilenet-ssd-postprocess", "0:1:2:3,60", 0.6);
        validate_tracking_detector(&detector).unwrap();
        for mode in ["yolov5", "yolov8", "yolov10"] {
            detector.decoder_mode = mode.to_string();
            validate_tracking_detector(&detector).unwrap();
        }
        detector.decoder_mode = "image_labeling".to_string();
        let error = validate_tracking_detector(&detector).unwrap_err();
        assert!(error.to_string().contains("tracking.enabled"), "{error:#}");
        assert!(
            error.to_string().contains("mobilenet-ssd-postprocess"),
            "{error:#}"
        );
    }

    #[test]
    fn metadata_json_sidecar_uses_expected_schema_and_never_overwrites() {
        let directory = tempfile::tempdir().unwrap();
        let jpeg = directory.path().join("frame00000001.jpg");
        fs::write(&jpeg, b"jpeg").unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
        let metadata = FrameMetadata::new(
            "cam0",
            &jpeg,
            time,
            640,
            360,
            vec![Detection {
                label: "person".to_string(),
                class_id: 0,
                score: 0.9,
                box_: BoxMetadata {
                    x: 1,
                    y: 2,
                    width: 3,
                    height: 4,
                },
                normalized_box: NormalizedBox {
                    xmin: 0.1,
                    ymin: 0.2,
                    xmax: 0.3,
                    ymax: 0.4,
                },
            }],
        );
        let sidecar = write_metadata_sidecar(&jpeg, &metadata).unwrap();
        assert_eq!(sidecar, directory.path().join("frame00000001.json"));
        let text = fs::read_to_string(&sidecar).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["camera_id"], "cam0");
        assert_eq!(value["filename"], "frame00000001.jpg");
        assert_eq!(value["timestamp"], "2023-11-14T22:13:20.123456789Z");
        assert_eq!(value["timestamp_unix_ns"], 1_700_000_000_123_456_789u64);
        assert_eq!(value["width"], 640);
        assert_eq!(value["height"], 360);
        assert_eq!(value["detections"][0]["label"], "person");
        assert_eq!(value["detections"][0]["class_id"], 0);
        assert_eq!(value["detections"][0]["box"]["width"], 3);

        let second = write_metadata_sidecar(&jpeg, &metadata);
        assert!(second.is_err());
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), text);
    }
}
