use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

use crate::config::{CameraConfig, PipelineConfig};
use crate::model::ResolvedDetector;

const Q_DROP_10: &str =
    "queue leaky=downstream max-size-buffers=10 max-size-bytes=0 max-size-time=0";
const Q_DROP_20: &str =
    "queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0";
const Q_DROP_30: &str =
    "queue leaky=downstream max-size-buffers=30 max-size-bytes=0 max-size-time=0";
const Q_DROP_50: &str =
    "queue leaky=downstream max-size-buffers=50 max-size-bytes=0 max-size-time=0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayTarget {
    Sink(String),
    InterVideo(String),
}

#[derive(Debug, Clone)]
pub struct OutputSpec {
    pub root: PathBuf,
    pub jpeg_quality: u32,
    pub start_index: u64,
    pub display: Option<DisplayTarget>,
    pub max_files: Option<u32>,
    pub cooldown_seconds: Option<u32>,
}

pub fn quote_gst(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

pub fn render_pipeline(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
    pipeline_config: &PipelineConfig,
) -> Result<String> {
    let uri = quote_gst(&camera.uri);
    let caps = quote_gst("video/x-raw");
    let model = quote_gst(&detector.model.to_string_lossy());
    let labels = quote_gst(&detector.labels.to_string_lossy());
    let decoder_mode = quote_gst(&detector.decoder_mode);
    let decoder_option3 = quote_gst(&detector.decoder_option3);
    let location = quote_gst(
        &output
            .root
            .join(&camera.id)
            .join("frame%08d.jpg")
            .to_string_lossy(),
    );
    let pacing = if camera.uri.starts_with("file://") {
        "identity sync=true ! "
    } else {
        ""
    };
    let custom = detector
        .custom
        .as_ref()
        .map(|value| format!(" custom={}", quote_gst(value)))
        .unwrap_or_default();
    let shared_key = format!(
        " shared-tensor-filter-key={}",
        quote_gst(&detector.shared_key)
    );
    let transform = match &detector.dequantization {
        Some(dequantization) => format!(
            " ! {Q_DROP_10} ! tensor_transform mode=arithmetic option={}",
            quote_gst(&dequantization.arithmetic_option())
        ),
        None => String::new(),
    };
    let max_files = output
        .max_files
        .map(|files| format!(" max-files={files}"))
        .unwrap_or_default();
    let save_framerate = output
        .cooldown_seconds
        .map(|seconds| format!("1/{seconds}"))
        .unwrap_or_else(|| format!("{}/1", camera.detect_fps));

    let source = format!(
        "uridecodebin3 name=source uri={uri} caps={caps} \
         ! {pacing}{Q_DROP_20} \
         ! videoconvert n-threads=1 ! videoscale n-threads=1 \
         ! video/x-raw,width={width},height={height},format=RGB ! tee name=raw",
        width = camera.width,
        height = camera.height,
    );

    let detect_branch = format!(
        "raw. ! {Q_DROP_20} ! videorate name=rate drop-only=true \
         ! video/x-raw,framerate={detect_fps}/1 \
         ! videoscale n-threads=1 \
         ! video/x-raw,width={input_width},height={input_height},format=RGB \
         ! tensor_converter \
         ! tensor_filter name=detector framework={framework} model={model}{custom}{shared_key}{transform} \
         ! tee name=det",
        detect_fps = camera.detect_fps,
        input_width = detector.input_width,
        input_height = detector.input_height,
        framework = detector.framework,
    );

    let overlay_branch = format!(
        "det. ! {Q_DROP_20} ! tensor_decoder name=decoder mode=bounding_boxes \
         option1={decoder_mode} option2={labels} option3={decoder_option3} \
         option4={width}:{height} option5={input_width}:{input_height} \
         ! {Q_DROP_20} ! comp.sink_1",
        width = camera.width,
        height = camera.height,
        input_width = detector.input_width,
        input_height = detector.input_height,
    );

    let video_branch = format!("raw. ! {Q_DROP_30} ! comp.sink_0");
    let compositor_latency = pipeline_config
        .compositor_latency_ms
        .saturating_mul(1_000_000);
    let compositor_prefix = format!(
        "compositor name=comp sink_0::zorder=1 sink_1::zorder=2 latency={compositor_latency} \
         ! {Q_DROP_20} ! videoconvert n-threads=1"
    );
    let display_sink = output.display.as_ref().map(|target| match target {
        DisplayTarget::Sink(sink) => format!("{sink} sync=false"),
        DisplayTarget::InterVideo(channel) => {
            format!("intervideosink channel={} sync=false", quote_gst(channel))
        }
    });
    let (compositor_defs, save_head) = match display_sink.as_deref() {
        Some(sink) => (
            format!(
                "{compositor_prefix} ! {Q_DROP_20} ! tee name=view\n\
                 view. ! {Q_DROP_10} ! videoconvert n-threads=1 ! {sink}\n"
            ),
            "view.".to_string(),
        ),
        None => (String::new(), compositor_prefix),
    };

    if detector.gate {
        let score_tensor = detector
            .gate_score_tensor
            .context("the detector gate has no score tensor")?;
        let frame_tensor = detector.output_tensors;
        let mux_chain = format!(
            "tensor_mux name=mux \
             ! tensor_if name=gate compared-value=A_VALUE \
               compared-value-option=0:0:0:0,{score_tensor} \
               supplied-value={threshold} operator=GE \
               then=TENSORPICK then-option={frame_tensor} else=SKIP",
            threshold = detector.score_threshold,
        );
        let compositor = format!(
            "{save_head} ! {Q_DROP_20} ! videorate name=save_rate drop-only=true \
             ! video/x-raw,framerate={save_framerate} ! tensor_converter \
             ! {Q_DROP_20} ! mux.sink_1",
        );
        let detector_to_mux = format!("det. ! {Q_DROP_20} ! mux.sink_0");
        let save = format!(
            "gate.src_0 ! {Q_DROP_20} ! tensor_decoder mode=direct_video \
             ! videoconvert n-threads=1 ! jpegenc quality={jpeg_quality} \
             ! {Q_DROP_50} ! multifilesink location={location} index={start_index}{max_files}",
            jpeg_quality = output.jpeg_quality,
            start_index = output.start_index,
        );
        Ok(format!(
            "{source}\n{detect_branch}\n{mux_chain}\n{detector_to_mux}\n\
             {compositor_defs}{compositor}\n{video_branch}\n{overlay_branch}\n{save}"
        ))
    } else {
        let save = format!(
            "{save_head} ! {Q_DROP_20} ! videorate name=save_rate drop-only=true \
             ! video/x-raw,framerate={save_framerate} \
             ! tensor_converter ! {Q_DROP_20} \
             ! tensor_decoder mode=direct_video ! videoconvert n-threads=1 \
             ! jpegenc quality={jpeg_quality} ! {Q_DROP_50} \
             ! multifilesink location={location} index={start_index}{max_files}",
            jpeg_quality = output.jpeg_quality,
            start_index = output.start_index,
        );
        Ok(format!(
            "{source}\n{detect_branch}\n{compositor_defs}{save}\n{video_branch}\n{overlay_branch}"
        ))
    }
}

pub fn preflight_detector(detector: &ResolvedDetector) -> Result<()> {
    let custom = detector
        .custom
        .as_ref()
        .map(|value| format!(" custom={}", quote_gst(value)))
        .unwrap_or_default();
    let description = format!(
        "videotestsrc num-buffers=1 pattern=black \
         ! video/x-raw,format=RGB,width={width},height={height} \
         ! tensor_converter ! tensor_filter framework={framework} model={model}{custom} \
           shared-tensor-filter-key={key} ! fakesink sync=false",
        width = detector.input_width,
        height = detector.input_height,
        framework = detector.framework,
        model = quote_gst(&detector.model.to_string_lossy()),
        key = quote_gst(&detector.shared_key),
    );
    let runner = PipelineRunner::build(&description)
        .context("cannot build the detector preflight pipeline")?;
    let result = runner
        .play()
        .and_then(|()| runner.wait_for_eos(Duration::from_secs(30)));
    runner.stop();
    result.context("the configured detector cannot be opened")
}

pub fn next_free_index(camera_dir: &Path) -> Result<u64> {
    let mut highest = 0u64;
    let entries = match fs::read_dir(camera_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(1),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", camera_dir.display()))
        }
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(number) = parse_frame_number(name) {
            highest = highest.max(number);
        }
    }
    Ok(highest + 1)
}

fn parse_frame_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("frame")?.strip_suffix(".jpg")?;
    if digits.len() != 8 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

struct FrameFile {
    path: PathBuf,
    number: u64,
    modified: Option<SystemTime>,
}

pub fn prune_camera_dir(
    camera_dir: &Path,
    max_files: Option<u32>,
    retention_days: Option<u32>,
    now: SystemTime,
) -> Result<usize> {
    if max_files.is_none() && retention_days.is_none() {
        return Ok(0);
    }

    let entries = match fs::read_dir(camera_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", camera_dir.display()))
        }
    };

    let mut frames = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(number) = parse_frame_number(name) else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => continue,
        };
        frames.push(FrameFile {
            path: entry.path(),
            number,
            modified: metadata.modified().ok(),
        });
    }

    let mut remove = vec![false; frames.len()];
    if let Some(days) = retention_days {
        let age = Duration::from_secs(u64::from(days) * 24 * 60 * 60);
        if let Some(cutoff) = now.checked_sub(age) {
            for (index, frame) in frames.iter().enumerate() {
                if frame.modified.is_some_and(|modified| modified < cutoff) {
                    remove[index] = true;
                }
            }
        }
    }

    if let Some(max_files) = max_files {
        let mut kept: Vec<usize> = frames
            .iter()
            .enumerate()
            .filter_map(|(index, _)| (!remove[index]).then_some(index))
            .collect();
        kept.sort_by_key(|&index| frames[index].number);
        let excess = kept.len().saturating_sub(max_files as usize);
        for &index in kept.iter().take(excess) {
            remove[index] = true;
        }
    }

    let mut deleted = 0;
    for (index, frame) in frames.iter().enumerate() {
        if !remove[index] {
            continue;
        }
        match fs::remove_file(&frame.path) {
            Ok(()) => deleted += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot remove {}", frame.path.display()))
            }
        }
    }
    Ok(deleted)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineEvent {
    Eos,
    Error(String),
}

pub struct PipelineRunner {
    pipeline: gst::Pipeline,
    bus: gst::Bus,
}

impl PipelineRunner {
    pub fn build(description: &str) -> Result<Self> {
        let element =
            gst::parse::launch(description).context("cannot build the GStreamer pipeline")?;
        let pipeline = element
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow::anyhow!("the parsed description is not a GStreamer pipeline"))?;
        let bus = pipeline
            .bus()
            .context("the GStreamer pipeline has no bus")?;
        Ok(Self { pipeline, bus })
    }

    pub fn pipeline(&self) -> &gst::Pipeline {
        &self.pipeline
    }

    pub fn play(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .context("cannot set the pipeline to PLAYING")?;
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }

    pub fn seek_to_start(&self) -> Result<()> {
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH, gst::ClockTime::ZERO)
            .context("cannot seek the pipeline back to the start")?;
        Ok(())
    }

    pub fn poll_event(&self, timeout: Duration) -> Result<Option<PipelineEvent>> {
        let timeout = gst::ClockTime::from_mseconds(timeout.as_millis() as u64);
        let Some(message) = self
            .bus
            .timed_pop_filtered(timeout, &[gst::MessageType::Eos, gst::MessageType::Error])
        else {
            return Ok(None);
        };

        match message.view() {
            gst::MessageView::Eos(_) => Ok(Some(PipelineEvent::Eos)),
            gst::MessageView::Error(message) => {
                let error = message.error();
                let detail = message
                    .debug()
                    .map(|debug| format!(" ({debug})"))
                    .unwrap_or_default();
                Ok(Some(PipelineEvent::Error(format!("{error}{detail}"))))
            }
            _ => Ok(None),
        }
    }

    pub fn wait_for_eos(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self.poll_event(Duration::from_millis(100))? {
                match event {
                    PipelineEvent::Eos => return Ok(()),
                    PipelineEvent::Error(error) => bail!("pipeline error: {error}"),
                }
            }
            if Instant::now() >= deadline {
                bail!("timed out waiting for end of stream");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_spaces_and_specials() {
        assert_eq!(
            quote_gst("/tmp/a b/model.tflite"),
            "\"/tmp/a b/model.tflite\""
        );
        assert_eq!(quote_gst("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    #[test]
    fn start_index_of_empty_or_missing_directory_is_one() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(next_free_index(directory.path()).unwrap(), 1);
        assert_eq!(
            next_free_index(&directory.path().join("missing")).unwrap(),
            1
        );
    }

    fn detector(
        decoder_mode: &str,
        output_order: Option<[u32; 4]>,
        gate: bool,
        dequantization: Option<crate::model::Dequantization>,
    ) -> ResolvedDetector {
        ResolvedDetector {
            framework: "edgetpu".to_string(),
            custom: Some("device_type:usb".to_string()),
            model: PathBuf::from("/tmp/a model.tflite"),
            labels: PathBuf::from("/tmp/coco labels.txt"),
            shared_key: "pharus-detector".to_string(),
            input_width: 300,
            input_height: 300,
            decoder_mode: decoder_mode.to_string(),
            output_order,
            output_tensors: if output_order.is_some() { 4 } else { 1 },
            output_type: if dequantization.is_some() {
                crate::model::TensorType::Uint8
            } else {
                crate::model::TensorType::Float32
            },
            dequantization,
            gate,
            gate_score_tensor: gate.then_some(2),
            score_threshold: 0.6,
            decoder_option3: if output_order.is_some() {
                "0:1:2:3,60".to_string()
            } else {
                "0:0.6:0.45".to_string()
            },
        }
    }

    fn camera() -> CameraConfig {
        CameraConfig {
            id: "cam0".to_string(),
            uri: "file:///tmp/a clip.mp4".to_string(),
            detect_fps: 2,
            width: 1280,
            height: 720,
            loop_: false,
        }
    }

    fn output() -> OutputSpec {
        OutputSpec {
            root: PathBuf::from("/tmp/detections with space"),
            jpeg_quality: 85,
            start_index: 7,
            display: None,
            max_files: None,
            cooldown_seconds: None,
        }
    }

    #[test]
    fn yolov5_pipeline_adds_the_model_dequantization() {
        let detector = detector(
            "yolov5",
            None,
            false,
            Some(crate::model::Dequantization {
                scale: 0.009883733,
                zero_point: 3,
            }),
        );
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains(
            "tensor_transform mode=arithmetic option=\"typecast:float32,add:-3,mul:0.009883733\""
        ));
        assert!(pipeline.contains("option1=\"yolov5\""));
        assert!(pipeline.contains("option5=300:300"));
        assert!(pipeline.contains("shared-tensor-filter-key=\"pharus-detector\""));
        assert!(!pipeline.contains("tensor_mux"));
    }

    #[test]
    fn float_pipeline_has_no_transform_and_uses_the_model_gate() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(!pipeline.contains("tensor_transform"));
        assert!(pipeline.contains("option1=\"mobilenet-ssd-postprocess\""));
        assert!(pipeline.contains("option3=\"0:1:2:3,60\""));
        assert!(pipeline.contains("compared-value-option=0:0:0:0,2"));
        assert!(pipeline.contains("then-option=4"));
    }

    #[test]
    fn file_paths_and_uris_are_quoted_in_the_pipeline() {
        let detector = detector("yolov5", None, false, None);
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("uri=\"file:///tmp/a clip.mp4\""));
        assert!(pipeline.contains("model=\"/tmp/a model.tflite\""));
        assert!(pipeline.contains("option2=\"/tmp/coco labels.txt\""));
        assert!(pipeline.contains("location=\"/tmp/detections with space/cam0/frame%08d.jpg\""));
    }

    #[test]
    fn display_branch_uses_the_configured_sink() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.display = Some(DisplayTarget::Sink("autovideosink".to_string()));
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("tee name=view"));
        assert!(pipeline.contains("view. !"));
        assert!(pipeline.contains("autovideosink sync=false"));

        output.display = None;
        let plain =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(!plain.contains("tee name=view"));
    }

    #[test]
    fn tiled_display_branch_uses_an_intervideo_channel() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.display = Some(DisplayTarget::InterVideo("cam0".to_string()));
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("tee name=view"));
        assert!(pipeline.contains("intervideosink channel=\"cam0\" sync=false"));
        assert!(!pipeline.contains("ximagesink"));
    }

    #[test]
    fn cooldown_sets_the_save_rate() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.cooldown_seconds = Some(5);
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline
            .contains("videorate name=save_rate drop-only=true ! video/x-raw,framerate=1/5"));

        output.cooldown_seconds = None;
        let regular =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(
            regular.contains("videorate name=save_rate drop-only=true ! video/x-raw,framerate=2/1")
        );
    }

    #[test]
    fn multifilesink_gets_the_configured_file_cap() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.max_files = Some(250);
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("index=7 max-files=250"));

        output.max_files = None;
        let unlimited =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(!unlimited.contains("max-files"));
    }

    #[test]
    fn every_camera_uses_the_same_shared_key() {
        let detector = detector("yolov5", None, false, None);
        let first =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        let mut second_camera = camera();
        second_camera.id = "cam1".to_string();
        let second = render_pipeline(
            &detector,
            &second_camera,
            &output(),
            &PipelineConfig::default(),
        )
        .unwrap();
        assert_eq!(
            first
                .matches("shared-tensor-filter-key=\"pharus-detector\"")
                .count(),
            1
        );
        assert_eq!(
            second
                .matches("shared-tensor-filter-key=\"pharus-detector\"")
                .count(),
            1
        );
    }

    #[test]
    fn start_index_follows_the_highest_frame_number() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("frame00000041.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame00000007.jpg"), b"x").unwrap();
        fs::write(directory.path().join("unrelated.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame0000009.jpg"), b"x").unwrap();
        assert_eq!(next_free_index(directory.path()).unwrap(), 42);
    }

    fn write_frame(directory: &Path, number: u64) -> PathBuf {
        let path = directory.join(format!("frame{number:08}.jpg"));
        fs::write(&path, b"x").unwrap();
        path
    }

    fn set_modified(path: &Path, modified: SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn prune_removes_the_oldest_frames_over_the_cap() {
        let directory = tempfile::tempdir().unwrap();
        for number in 1..=5 {
            write_frame(directory.path(), number);
        }
        let removed = prune_camera_dir(directory.path(), Some(2), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 3);
        assert!(!directory.path().join("frame00000001.jpg").exists());
        assert!(!directory.path().join("frame00000003.jpg").exists());
        assert!(directory.path().join("frame00000004.jpg").exists());
        assert!(directory.path().join("frame00000005.jpg").exists());
    }

    #[test]
    fn prune_removes_frames_older_than_the_retention() {
        let directory = tempfile::tempdir().unwrap();
        let old = write_frame(directory.path(), 1);
        let recent = write_frame(directory.path(), 2);
        let now = SystemTime::now();
        set_modified(&old, now - Duration::from_secs(10 * 24 * 60 * 60));
        set_modified(&recent, now);

        let removed = prune_camera_dir(directory.path(), None, Some(5), now).unwrap();
        assert_eq!(removed, 1);
        assert!(!old.exists());
        assert!(recent.exists());
    }

    #[test]
    fn prune_never_touches_unrelated_files() {
        let directory = tempfile::tempdir().unwrap();
        let unrelated = directory.path().join("notes.txt");
        fs::write(&unrelated, b"keep").unwrap();
        set_modified(
            &unrelated,
            SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60),
        );
        write_frame(directory.path(), 1);

        let removed =
            prune_camera_dir(directory.path(), Some(1), Some(1), SystemTime::now()).unwrap();
        assert_eq!(removed, 0);
        assert!(unrelated.exists());
        assert!(directory.path().join("frame00000001.jpg").exists());
    }

    #[test]
    fn prune_is_a_no_op_when_both_limits_are_unset() {
        let directory = tempfile::tempdir().unwrap();
        write_frame(directory.path(), 1);
        let removed = prune_camera_dir(directory.path(), None, None, SystemTime::now()).unwrap();
        assert_eq!(removed, 0);
        assert!(directory.path().join("frame00000001.jpg").exists());
    }
}

#[cfg(test)]
mod latency_tests {
    use super::*;
    use crate::model::{Dequantization, TensorType};

    fn detector() -> ResolvedDetector {
        ResolvedDetector {
            framework: "edgetpu".to_string(),
            custom: Some("device_type:usb".to_string()),
            model: PathBuf::from("/tmp/model.tflite"),
            labels: PathBuf::from("/tmp/labels.txt"),
            shared_key: "pharus-detector".to_string(),
            input_width: 96,
            input_height: 96,
            decoder_mode: "yolov5".to_string(),
            output_order: None,
            output_tensors: 1,
            output_type: TensorType::Uint8,
            dequantization: Some(Dequantization {
                scale: 1.0,
                zero_point: 0,
            }),
            gate: false,
            gate_score_tensor: None,
            score_threshold: 0.25,
            decoder_option3: "0:0.25:0.45".to_string(),
        }
    }

    #[test]
    fn compositor_latency_is_rendered_in_nanoseconds() {
        let camera = CameraConfig {
            id: "cam0".to_string(),
            uri: "file:///tmp/clip.mp4".to_string(),
            detect_fps: 2,
            width: 320,
            height: 240,
            loop_: false,
        };
        let output = OutputSpec {
            root: PathBuf::from("/tmp/out"),
            jpeg_quality: 85,
            start_index: 1,
            display: None,
            max_files: None,
            cooldown_seconds: None,
        };
        let config = PipelineConfig {
            compositor_latency_ms: 250,
        };
        let pipeline = render_pipeline(&detector(), &camera, &output, &config).unwrap();
        assert!(pipeline.contains("latency=250000000"));
    }
}
