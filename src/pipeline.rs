use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

use crate::config::{CameraConfig, MotionConfig, NamingMode, PipelineConfig};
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
    pub naming: NamingMode,
    pub start_index: u64,
    pub display: Option<DisplayTarget>,
    pub max_files: Option<u32>,
    pub cooldown_seconds: Option<u32>,
    pub metadata: bool,
    pub label_filter: Vec<String>,
    pub raw_frames: bool,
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

pub fn nnstreamer_available() -> bool {
    if gst::init().is_err() {
        return false;
    }
    [
        "tensor_converter",
        "tensor_filter",
        "tensor_decoder",
        "tensor_mux",
        "tensor_if",
        "tensor_demux",
    ]
    .iter()
    .all(|name| gst::ElementFactory::find(name).is_some())
}

pub fn render_pipeline(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
    pipeline_config: &PipelineConfig,
) -> Result<String> {
    render_pipeline_with_stats(detector, camera, output, pipeline_config, false)
}

pub fn render_pipeline_with_stats(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
    pipeline_config: &PipelineConfig,
    stats_enabled: bool,
) -> Result<String> {
    render_pipeline_with_features(
        detector,
        camera,
        output,
        pipeline_config,
        stats_enabled,
        false,
    )
}

pub fn render_pipeline_with_features(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
    pipeline_config: &PipelineConfig,
    stats_enabled: bool,
    index_enabled: bool,
) -> Result<String> {
    render_pipeline_with_features_and_motion(
        detector,
        camera,
        output,
        pipeline_config,
        stats_enabled,
        index_enabled,
        &MotionConfig::default(),
    )
}

pub fn render_pipeline_with_features_and_motion(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
    pipeline_config: &PipelineConfig,
    stats_enabled: bool,
    index_enabled: bool,
    motion: &MotionConfig,
) -> Result<String> {
    render_pipeline_with_features_and_motion_and_tracking(
        detector,
        camera,
        output,
        pipeline_config,
        stats_enabled,
        index_enabled,
        motion,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_pipeline_with_features_and_motion_and_tracking(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
    pipeline_config: &PipelineConfig,
    stats_enabled: bool,
    index_enabled: bool,
    motion: &MotionConfig,
    tracking_enabled: bool,
) -> Result<String> {
    motion.validate()?;
    let uri = quote_gst(&camera.uri);
    let caps = quote_gst("video/x-raw");
    let model = quote_gst(&detector.model.to_string_lossy());
    let labels = quote_gst(&detector.labels.to_string_lossy());
    let decoder_mode = quote_gst(&detector.decoder_mode);
    let decoder_option3 = quote_gst(&detector.decoder_option3);
    let camera_dir = output.root.join(&camera.id);
    let label_filter = !output.label_filter.is_empty();
    let detection_filter = crate::metadata::requires_detection_filter(detector)
        && (output.metadata || label_filter || stats_enabled || index_enabled || tracking_enabled);
    let stats_detections = stats_enabled && crate::metadata::supports_detection_decoder(detector);
    let index_detections = index_enabled && crate::metadata::supports_detection_decoder(detector);
    let tracking_detections =
        tracking_enabled && crate::metadata::supports_detection_decoder(detector);
    let needs_detections = output.metadata
        || label_filter
        || stats_detections
        || index_detections
        || tracking_detections
        || detection_filter;
    let latency = if stats_enabled { " latency=1" } else { "" };
    let sink_name = if stats_enabled {
        " name=frame_sink"
    } else {
        ""
    };
    let raw_sink_name = if stats_enabled {
        " name=raw_frame_sink"
    } else {
        ""
    };
    let staging = output.naming == NamingMode::Timestamp
        || label_filter
        || output.raw_frames
        || detection_filter;
    let max_files = if index_enabled {
        String::new()
    } else {
        output
            .max_files
            .map(|files| format!(" max-files={files}"))
            .unwrap_or_default()
    };
    let (location, sink_options) = if staging {
        (
            quote_gst(&camera_dir.join("frame_pending%08d.jpg").to_string_lossy()),
            " index=1 post-messages=true".to_string(),
        )
    } else {
        let post_messages = if output.metadata || index_enabled {
            " post-messages=true"
        } else {
            ""
        };
        (
            quote_gst(&camera_dir.join("frame%08d.jpg").to_string_lossy()),
            format!(" index={}{max_files}{post_messages}", output.start_index),
        )
    };
    let raw_location = quote_gst(
        &camera_dir
            .join("frame_pending%08d_raw.jpg")
            .to_string_lossy(),
    );
    let metadata_branch = if needs_detections {
        format!(
            "det. ! {Q_DROP_20} ! appsink name=metadata_sink sync=false async=false \
             emit-signals=false max-buffers=16 leaky-type=downstream"
        )
    } else {
        String::new()
    };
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
    let save_framerate = output
        .cooldown_seconds
        .map(|seconds| format!("1/{seconds}"))
        .unwrap_or_else(|| format!("{}/1", camera.detect_fps));
    let motion_gate = if motion.enabled {
        format!(
            " ! motiongate name=motion_gate analysis-width={} analysis-height={} \
             pixel-threshold={} min-changed-ratio={} hold-seconds={} evaluation-interval-ms={}",
            motion.analysis_width,
            motion.analysis_height,
            motion.pixel_threshold,
            motion.min_changed_ratio,
            motion.hold_seconds,
            motion.evaluation_interval_ms,
        )
    } else {
        String::new()
    };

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
         ! video/x-raw,framerate={detect_fps}/1{motion_gate} \
         ! videoscale n-threads=1 \
         ! video/x-raw,width={input_width},height={input_height},format=RGB \
         ! tensor_converter \
         ! tensor_filter name=detector framework={framework} model={model}{custom}{shared_key}{latency}{transform} \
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
         ! {Q_DROP_20} ! videoconvert n-threads=1 ! video/x-raw,format=RGB"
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

    if motion.enabled {
        let metadata_line = if metadata_branch.is_empty() {
            String::new()
        } else {
            format!("\n{metadata_branch}")
        };
        let score_gate_for = |name: &str| -> Result<String> {
            if detector.gate {
                let score_tensor = detector
                    .gate_score_tensor
                    .context("the detector gate has no score tensor")?;
                Ok(format!(
                    " ! scoregate name={name} score-tensor-index={} threshold={}",
                    score_tensor + 1,
                    detector.score_threshold,
                ))
            } else {
                Ok(String::new())
            }
        };
        let annotated_gate = score_gate_for(crate::score_gate::SCORE_GATE_NAME)?;
        let annotated_chain = format!(
            "tensor_mux name=mux{annotated_gate} ! {Q_DROP_20} \
             ! tensor_decoder mode=direct_video ! videoconvert n-threads=1 \
             ! jpegenc quality={jpeg_quality} ! {Q_DROP_50} \
             ! multifilesink location={location}{sink_options}{sink_name}",
            jpeg_quality = output.jpeg_quality,
        );
        let detector_to_annotated = format!("det. ! {Q_DROP_20} ! mux.sink_1");
        let annotated_to_mux = format!(
            "{save_head} ! {Q_DROP_20} ! videorate name=save_rate drop-only=true \
             ! video/x-raw,framerate={save_framerate} ! tensor_converter \
             ! {Q_DROP_20} ! mux.sink_0"
        );
        if output.raw_frames {
            let raw_gate = score_gate_for("score_gate_raw")?;
            let raw_chain = format!(
                "tensor_mux name=mux_raw{raw_gate} ! {Q_DROP_20} \
                 ! tensor_decoder mode=direct_video ! videoconvert n-threads=1 \
                 ! jpegenc quality={jpeg_quality} ! {Q_DROP_50} \
                 ! multifilesink location={raw_location} \
                   index=1 post-messages=true{raw_sink_name}",
                jpeg_quality = output.jpeg_quality,
            );
            let detector_to_raw = format!("det. ! {Q_DROP_20} ! mux_raw.sink_1");
            let raw_to_mux = format!(
                "raw. ! {Q_DROP_20} ! videorate name=save_rate_raw drop-only=true \
                 ! video/x-raw,framerate={save_framerate} ! tensor_converter \
                 ! {Q_DROP_20} ! mux_raw.sink_0"
            );
            return Ok(format!(
                "{source}\n{detect_branch}\n{annotated_chain}\n\
                 {compositor_defs}{annotated_to_mux}\n{detector_to_annotated}\n\
                 {raw_chain}\n{raw_to_mux}\n{detector_to_raw}\n\
                 {video_branch}\n{overlay_branch}{metadata_line}"
            ));
        }
        return Ok(format!(
            "{source}\n{detect_branch}\n{annotated_chain}\n\
             {compositor_defs}{annotated_to_mux}\n{detector_to_annotated}\n\
             {video_branch}\n{overlay_branch}{metadata_line}"
        ));
    }

    if output.raw_frames {
        let frame_tensor = detector.output_tensors;
        let raw_tensor = frame_tensor + 1;
        let detector_to_mux = format!("det. ! {Q_DROP_20} ! mux.sink_0");
        let annotated_to_mux = format!(
            "{save_head} ! {Q_DROP_20} ! videorate name=save_rate drop-only=true \
             ! video/x-raw,framerate={save_framerate} ! tensor_converter \
             ! {Q_DROP_20} ! mux.sink_1"
        );
        let raw_to_mux = format!(
            "raw. ! {Q_DROP_20} ! videorate name=save_rate_raw drop-only=true \
             ! video/x-raw,framerate={save_framerate} ! tensor_converter \
             ! {Q_DROP_20} ! mux.sink_2"
        );
        let mux_chain = if detector.gate {
            let score_tensor = detector
                .gate_score_tensor
                .context("the detector gate has no score tensor")?;
            format!(
                "tensor_mux name=mux \
                 ! tensor_if name=gate compared-value=A_VALUE \
                   compared-value-option=0:0:0:0,{score_tensor} \
                   supplied-value={threshold} operator=GE \
                   then=TENSORPICK then-option={frame_tensor},{raw_tensor} else=SKIP\n\
                 gate.src_0 ! tensor_demux name=demux tensorpick=0,1",
                threshold = detector.score_threshold,
            )
        } else {
            format!(
                "tensor_mux name=mux \
                 ! tensor_demux name=demux tensorpick={frame_tensor},{raw_tensor}"
            )
        };
        let annotated_save = format!(
            "demux.src_0 ! {Q_DROP_20} ! tensor_decoder mode=direct_video \
             ! videoconvert n-threads=1 ! jpegenc quality={jpeg_quality} \
             ! {Q_DROP_50} ! multifilesink location={location}{sink_options}{sink_name}",
            jpeg_quality = output.jpeg_quality,
        );
        let raw_save = format!(
            "demux.src_1 ! {Q_DROP_20} ! tensor_decoder mode=direct_video \
             ! videoconvert n-threads=1 ! jpegenc quality={jpeg_quality} \
             ! {Q_DROP_50} ! multifilesink location={raw_location} \
               index=1 post-messages=true{raw_sink_name}",
            jpeg_quality = output.jpeg_quality,
        );
        let metadata_line = if metadata_branch.is_empty() {
            String::new()
        } else {
            format!("\n{metadata_branch}")
        };
        return Ok(format!(
            "{source}\n{detect_branch}\n{mux_chain}\n{detector_to_mux}\n\
             {compositor_defs}{annotated_to_mux}\n{raw_to_mux}\n{video_branch}\n\
             {overlay_branch}{metadata_line}\n{annotated_save}\n{raw_save}"
        ));
    }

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
             ! {Q_DROP_50} ! multifilesink location={location}{sink_options}{sink_name}",
            jpeg_quality = output.jpeg_quality,
        );
        let metadata_line = if metadata_branch.is_empty() {
            String::new()
        } else {
            format!("\n{metadata_branch}")
        };
        Ok(format!(
            "{source}\n{detect_branch}\n{mux_chain}\n{detector_to_mux}\n\
             {compositor_defs}{compositor}\n{video_branch}\n{overlay_branch}{metadata_line}\n{save}"
        ))
    } else {
        let save = format!(
            "{save_head} ! {Q_DROP_20} ! videorate name=save_rate drop-only=true \
             ! video/x-raw,framerate={save_framerate} \
             ! tensor_converter ! {Q_DROP_20} \
             ! tensor_decoder mode=direct_video ! videoconvert n-threads=1 \
             ! jpegenc quality={jpeg_quality} ! {Q_DROP_50} \
             ! multifilesink location={location}{sink_options}{sink_name}",
            jpeg_quality = output.jpeg_quality,
        );
        let metadata_line = if metadata_branch.is_empty() {
            String::new()
        } else {
            format!("\n{metadata_branch}")
        };
        Ok(format!(
            "{source}\n{detect_branch}\n{compositor_defs}{save}\n{video_branch}\n{overlay_branch}{metadata_line}"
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
        if let Some(number) = parse_frame_number(name)
            .or_else(|| parse_counter_sidecar_number(name))
            .or_else(|| parse_raw_counter_number(name, ".jpg"))
            .or_else(|| parse_raw_counter_number(name, ".json"))
        {
            highest = highest.max(number);
        }
    }
    Ok(highest + 1)
}

fn parse_frame_number(name: &str) -> Option<u64> {
    parse_counter_name(name, ".jpg")
}

fn parse_counter_sidecar_number(name: &str) -> Option<u64> {
    parse_counter_name(name, ".json")
}

fn parse_counter_name(name: &str, extension: &str) -> Option<u64> {
    let digits = name.strip_prefix("frame")?.strip_suffix(extension)?;
    if digits.len() != 8 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn parse_raw_counter_number(name: &str, extension: &str) -> Option<u64> {
    let suffix = format!("_raw{extension}");
    let stem = name.strip_suffix(&suffix)?;
    parse_counter_name(&format!("{stem}.jpg"), ".jpg")
}

pub fn raw_frame_path(frame: &Path) -> PathBuf {
    let Some(name) = frame.file_name().and_then(|name| name.to_str()) else {
        return frame.with_extension("raw.jpg");
    };
    match name.strip_suffix(".jpg") {
        Some(stem) => frame.with_file_name(format!("{stem}_raw.jpg")),
        None => frame.with_extension("raw.jpg"),
    }
}

fn annotated_path_from_raw_path(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix("_raw.jpg")?;
    Some(path.with_file_name(format!("{stem}.jpg")))
}

pub fn parse_raw_frame_name(name: &str) -> Option<FrameName> {
    let stem = name.strip_suffix("_raw.jpg")?;
    parse_frame_name(&format!("{stem}.jpg"))
}

pub fn metadata_sidecar_path(frame: &Path) -> PathBuf {
    frame.with_extension("json")
}

pub fn format_utc_timestamp(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second, nanos) = utc_parts(time);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{nanos:09}Z")
}

pub fn unix_time_ns(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameName {
    Counter(u64),
    Timestamp(SystemTime),
}

pub fn parse_frame_name(name: &str) -> Option<FrameName> {
    if let Some(number) = parse_frame_number(name) {
        return Some(FrameName::Counter(number));
    }
    parse_timestamped_frame_name(name).map(FrameName::Timestamp)
}

pub fn timestamped_frame_name(time: SystemTime) -> String {
    let (year, month, day, hour, minute, second, nanos) = utc_parts(time);
    format!("frame_{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}.{nanos:09}Z.jpg")
}

pub(crate) fn utc_parts(time: SystemTime) -> (i64, u32, u32, u32, u32, u32, u32) {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_seconds = duration.as_secs();
    let nanos = duration.subsec_nanos();
    let days = total_seconds.div_euclid(86_400) as i64;
    let seconds_of_day = total_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (seconds_of_day / 3_600) as u32,
        (seconds_of_day % 3_600 / 60) as u32,
        (seconds_of_day % 60) as u32,
        nanos,
    )
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day = i64::from(day);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub fn parse_timestamped_frame_name(name: &str) -> Option<SystemTime> {
    let body = name.strip_prefix("frame_")?.strip_suffix(".jpg")?;
    let timestamp = match body.rsplit_once('_') {
        Some((timestamp, suffix))
            if !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            timestamp
        }
        _ => body,
    };
    let bytes = timestamp.as_bytes();
    if bytes.len() != 26 || bytes[8] != b'T' || bytes[15] != b'.' || bytes[25] != b'Z' {
        return None;
    }
    if !bytes[..8].iter().all(u8::is_ascii_digit)
        || !bytes[9..15].iter().all(u8::is_ascii_digit)
        || !bytes[16..25].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let field =
        |range: std::ops::Range<usize>| -> Option<u32> { timestamp.get(range)?.parse().ok() };
    let year: i64 = timestamp.get(..4)?.parse().ok()?;
    let month = field(4..6)?;
    let day = field(6..8)?;
    let hour = field(9..11)?;
    let minute = field(11..13)?;
    let second = field(13..15)?;
    let nanos = field(16..25)?;
    if month == 0 || month > 12 || day == 0 || day > 31 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?;
    let time = UNIX_EPOCH.checked_add(Duration::new(u64::try_from(seconds).ok()?, nanos))?;
    let canonical = timestamped_frame_name(time);
    let canonical = canonical.strip_prefix("frame_")?.strip_suffix(".jpg")?;
    (canonical == timestamp).then_some(time)
}

pub fn timestamped_frame_path(camera_dir: &Path, time: SystemTime) -> PathBuf {
    camera_dir.join(timestamped_frame_name(time))
}

pub fn unique_timestamped_frame_path(camera_dir: &Path, time: SystemTime) -> PathBuf {
    let base = timestamped_frame_name(time);
    let stem = base.strip_suffix(".jpg").unwrap_or(&base);
    let mut suffix = 0u64;
    loop {
        let candidate = if suffix == 0 {
            camera_dir.join(&base)
        } else {
            camera_dir.join(format!("{stem}_{suffix}.jpg"))
        };
        if !frame_pair_is_occupied(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

pub fn rename_to_timestamped(
    source: &Path,
    camera_dir: &Path,
    time: SystemTime,
) -> Result<PathBuf> {
    let base = timestamped_frame_name(time);
    let stem = base
        .strip_suffix(".jpg")
        .context("the timestamped frame name has no .jpg suffix")?;
    let mut suffix = 0u64;
    loop {
        let target = if suffix == 0 {
            camera_dir.join(&base)
        } else {
            camera_dir.join(format!("{stem}_{suffix}.jpg"))
        };
        if metadata_sidecar_path(&target).exists() {
            suffix = suffix
                .checked_add(1)
                .context("too many timestamped frame name collisions")?;
            continue;
        }
        match move_without_overwrite(source, &target) {
            Ok(()) => return Ok(target),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                suffix = suffix
                    .checked_add(1)
                    .context("too many timestamped frame name collisions")?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot rename {} to {}", source.display(), target.display())
                })
            }
        }
    }
}

pub fn rename_to_counter(
    source: &Path,
    camera_dir: &Path,
    next_index: &mut u64,
) -> Result<PathBuf> {
    loop {
        let target = camera_dir.join(format!("frame{:08}.jpg", *next_index));
        if metadata_sidecar_path(&target).exists() {
            *next_index = next_index
                .checked_add(1)
                .context("too many counter frame name collisions")?;
            continue;
        }
        match move_without_overwrite(source, &target) {
            Ok(()) => {
                *next_index = next_index
                    .checked_add(1)
                    .context("too many counter frame name collisions")?;
                return Ok(target);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                *next_index = next_index
                    .checked_add(1)
                    .context("too many counter frame name collisions")?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot rename {} to {}", source.display(), target.display())
                })
            }
        }
    }
}

fn frame_pair_is_occupied(annotated: &Path) -> bool {
    let raw = raw_frame_path(annotated);
    annotated.exists()
        || raw.exists()
        || metadata_sidecar_path(annotated).exists()
        || metadata_sidecar_path(&raw).exists()
}

fn move_pair_without_overwrite(
    annotated_source: &Path,
    annotated_target: &Path,
    raw_source: &Path,
    raw_target: &Path,
) -> io::Result<()> {
    move_without_overwrite(annotated_source, annotated_target)?;
    match move_without_overwrite(raw_source, raw_target) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = move_without_overwrite(annotated_target, annotated_source);
            Err(error)
        }
    }
}

pub fn rename_to_timestamped_pair(
    annotated_source: &Path,
    raw_source: &Path,
    camera_dir: &Path,
    time: SystemTime,
) -> Result<(PathBuf, PathBuf)> {
    let base = timestamped_frame_name(time);
    let stem = base
        .strip_suffix(".jpg")
        .context("the timestamped frame name has no .jpg suffix")?;
    let mut suffix = 0u64;
    loop {
        let target = if suffix == 0 {
            camera_dir.join(&base)
        } else {
            camera_dir.join(format!("{stem}_{suffix}.jpg"))
        };
        let raw_target = raw_frame_path(&target);
        if frame_pair_is_occupied(&target) {
            suffix = suffix
                .checked_add(1)
                .context("too many timestamped frame name collisions")?;
            continue;
        }
        match move_pair_without_overwrite(annotated_source, &target, raw_source, &raw_target) {
            Ok(()) => return Ok((target, raw_target)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                suffix = suffix
                    .checked_add(1)
                    .context("too many timestamped frame name collisions")?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot rename {} and {} to {}",
                        annotated_source.display(),
                        raw_source.display(),
                        target.display()
                    )
                })
            }
        }
    }
}

pub fn rename_to_counter_pair(
    annotated_source: &Path,
    raw_source: &Path,
    camera_dir: &Path,
    next_index: &mut u64,
) -> Result<(PathBuf, PathBuf)> {
    loop {
        let target = camera_dir.join(format!("frame{:08}.jpg", *next_index));
        let raw_target = raw_frame_path(&target);
        if frame_pair_is_occupied(&target) {
            *next_index = next_index
                .checked_add(1)
                .context("too many counter frame name collisions")?;
            continue;
        }
        match move_pair_without_overwrite(annotated_source, &target, raw_source, &raw_target) {
            Ok(()) => {
                *next_index = next_index
                    .checked_add(1)
                    .context("too many counter frame name collisions")?;
                return Ok((target, raw_target));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                *next_index = next_index
                    .checked_add(1)
                    .context("too many counter frame name collisions")?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot rename {} and {} to {}",
                        annotated_source.display(),
                        raw_source.display(),
                        target.display()
                    )
                })
            }
        }
    }
}

fn move_without_overwrite(source: &Path, target: &Path) -> io::Result<()> {
    match fs::hard_link(source, target) {
        Ok(()) => fs::remove_file(source),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
        Err(_) => copy_without_overwrite(source, target),
    }
}

fn copy_without_overwrite(source: &Path, target: &Path) -> io::Result<()> {
    let mut input = fs::File::open(source)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let copied = io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
    drop(output);
    if let Err(error) = copied {
        let _ = fs::remove_file(target);
        return Err(error);
    }
    fs::remove_file(source)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFrame {
    pub filename: PathBuf,
    pub index: i32,
    pub timestamp_ns: u64,
}

pub fn saved_frame(message: &gst::Message) -> Option<SavedFrame> {
    let gst::MessageView::Element(element) = message.view() else {
        return None;
    };
    let structure = element.structure()?;
    if structure.name() != "GstMultiFileSink" {
        return None;
    }
    let filename: String = structure.get("filename").ok()?;
    let index: i32 = structure.get("index").ok()?;
    let timestamp_ns: u64 = structure.get("timestamp").ok()?;
    Some(SavedFrame {
        filename: PathBuf::from(filename),
        index,
        timestamp_ns,
    })
}

pub fn rename_saved_frame(
    message: &gst::Message,
    camera_dir: &Path,
    now: SystemTime,
) -> Result<Option<PathBuf>> {
    let Some(saved) = saved_frame(message) else {
        return Ok(None);
    };
    rename_to_timestamped(&saved.filename, camera_dir, now).map(Some)
}

pub fn remove_pending_frames(camera_dir: &Path) -> Result<usize> {
    let entries = match fs::read_dir(camera_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", camera_dir.display()))
        }
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_pending_frame_name(name) {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot remove {}", entry.path().display()))
            }
        }
    }
    Ok(removed)
}

fn is_pending_frame_name(name: &str) -> bool {
    let Some(rest) = name.strip_suffix(".jpg") else {
        return false;
    };
    let rest = rest.strip_suffix("_raw").unwrap_or(rest);
    let Some(digits) = rest.strip_prefix("frame_pending") else {
        return false;
    };
    digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit())
}

struct FrameFile {
    path: PathBuf,
    raw: Option<PathBuf>,
    name: FrameName,
    modified: Option<SystemTime>,
}

impl FrameFile {
    fn capture_time(&self) -> Option<SystemTime> {
        match self.name {
            FrameName::Counter(_) => self.modified,
            FrameName::Timestamp(timestamp) => Some(timestamp),
        }
    }

    fn counter_number(&self) -> Option<u64> {
        match self.name {
            FrameName::Counter(number) => Some(number),
            FrameName::Timestamp(_) => None,
        }
    }
}

pub fn prune_camera_dir(
    camera_dir: &Path,
    max_files: Option<u32>,
    retention_days: Option<u32>,
    now: SystemTime,
) -> Result<usize> {
    Ok(prune_camera_dir_collect(camera_dir, max_files, retention_days, now)?.len())
}

pub fn prune_camera_dir_collect(
    camera_dir: &Path,
    max_files: Option<u32>,
    retention_days: Option<u32>,
    now: SystemTime,
) -> Result<Vec<PathBuf>> {
    if max_files.is_none() && retention_days.is_none() {
        return Ok(Vec::new());
    }

    let entries = match fs::read_dir(camera_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", camera_dir.display()))
        }
    };

    let mut annotated = std::collections::HashMap::new();
    let mut raw_entries = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => continue,
        };
        if let Some(frame_name) = parse_frame_name(name) {
            annotated.insert(
                entry.path(),
                FrameFile {
                    path: entry.path(),
                    raw: None,
                    name: frame_name,
                    modified: metadata.modified().ok(),
                },
            );
        } else if let Some(raw_name) = parse_raw_frame_name(name) {
            raw_entries.push((entry.path(), raw_name, metadata.modified().ok()));
        }
    }
    for (raw_path, raw_name, raw_modified) in raw_entries {
        if let Some(annotated_path) = annotated_path_from_raw_path(&raw_path) {
            if let Some(frame) = annotated.get_mut(&annotated_path) {
                frame.raw = Some(raw_path);
                continue;
            }
        }
        annotated.insert(
            raw_path.clone(),
            FrameFile {
                path: raw_path,
                raw: None,
                name: raw_name,
                modified: raw_modified,
            },
        );
    }
    let frames: Vec<FrameFile> = annotated.into_values().collect();

    let mut remove = vec![false; frames.len()];
    if let Some(days) = retention_days {
        let age = Duration::from_secs(u64::from(days) * 24 * 60 * 60);
        if let Some(cutoff) = now.checked_sub(age) {
            for (index, frame) in frames.iter().enumerate() {
                if frame.capture_time().is_some_and(|time| time < cutoff) {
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
        let has_timestamp = frames
            .iter()
            .any(|frame| matches!(frame.name, FrameName::Timestamp(_)));
        if has_timestamp {
            kept.sort_by(|&left, &right| {
                let left = &frames[left];
                let right = &frames[right];
                let left_time = left.capture_time().unwrap_or(UNIX_EPOCH);
                let right_time = right.capture_time().unwrap_or(UNIX_EPOCH);
                left_time
                    .cmp(&right_time)
                    .then_with(|| left.path.cmp(&right.path))
            });
        } else {
            kept.sort_by_key(|&index| frames[index].counter_number().unwrap_or(0));
        }
        let excess = kept.len().saturating_sub(max_files as usize);
        for &index in kept.iter().take(excess) {
            remove[index] = true;
        }
    }

    let mut removed = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        if !remove[index] {
            continue;
        }
        match fs::remove_file(&frame.path) {
            Ok(()) => removed.push(frame.path.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot remove {}", frame.path.display()))
            }
        }
        remove_sidecar_if_file(&frame.path)?;
        if let Some(raw) = &frame.raw {
            match fs::remove_file(raw) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot remove {}", raw.display()))
                }
            }
            remove_sidecar_if_file(raw)?;
        }
    }
    Ok(removed)
}

fn remove_sidecar_if_file(frame: &Path) -> Result<()> {
    let sidecar = metadata_sidecar_path(frame);
    match fs::symlink_metadata(&sidecar) {
        Ok(metadata) if metadata.is_file() => match fs::remove_file(&sidecar) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", sidecar.display()))
            }
        },
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", sidecar.display()))
        }
    }
    Ok(())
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
        if description.contains(crate::motion::MOTION_GATE_ELEMENT)
            || description.contains(crate::score_gate::SCORE_GATE_ELEMENT)
        {
            crate::motion::register_motion_elements().context(
                "motion gating is enabled but a built-in motion gating element is unavailable",
            )?;
        }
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

    pub fn poll_message(&self, timeout: Duration) -> Option<gst::Message> {
        let timeout = gst::ClockTime::from_mseconds(timeout.as_millis() as u64);
        self.bus.timed_pop(timeout)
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
            naming: NamingMode::Counter,
            start_index: 7,
            display: None,
            max_files: None,
            cooldown_seconds: None,
            metadata: false,
            label_filter: Vec::new(),
            raw_frames: false,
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
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("uri=\"file:///tmp/a clip.mp4\""));
        assert!(pipeline.contains("model=\"/tmp/a model.tflite\""));
        assert!(pipeline.contains("option2=\"/tmp/coco labels.txt\""));
        assert!(pipeline.contains("location=\"/tmp/detections with space/cam0/frame%08d.jpg\""));
    }

    #[test]
    fn counter_naming_keeps_the_counter_location_and_options() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("location=\"/tmp/detections with space/cam0/frame%08d.jpg\""));
        assert!(pipeline.contains("multifilesink location="));
        assert!(pipeline.contains(" index=7"));
        assert!(!pipeline.contains("post-messages"));
        assert!(!pipeline.contains("frame_pending"));
    }

    #[test]
    fn metadata_adds_an_appsink_branch_and_counter_completion_messages() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.metadata = true;
        output.max_files = Some(250);
        output.cooldown_seconds = Some(4);
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains(
            "det. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0 \
             ! appsink name=metadata_sink sync=false async=false emit-signals=false \
             max-buffers=16 leaky-type=downstream"
        ));
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame%08d.jpg\" \
             index=7 max-files=250 post-messages=true"
        ));
        assert!(pipeline
            .contains("videorate name=save_rate drop-only=true ! video/x-raw,framerate=1/4"));
        assert!(pipeline.contains("compared-value-option=0:0:0:0,2"));

        output.naming = NamingMode::Timestamp;
        let timestamped =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(timestamped.contains("appsink name=metadata_sink"));
        assert!(timestamped.contains(
            "location=\"/tmp/detections with space/cam0/frame_pending%08d.jpg\" \
             index=1 post-messages=true"
        ));
        assert!(!timestamped.contains("max-files"));
    }

    #[test]
    fn metadata_default_pipeline_has_no_appsink_or_extra_messages() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(!pipeline.contains("appsink"));
        assert!(!pipeline.contains("metadata_sink"));
        assert!(!pipeline.contains("post-messages"));
        assert!(!pipeline.contains("shared-tensor-filter-key=\"pharus-detector\" latency=1"));
        assert!(!pipeline.contains("frame_sink"));
    }

    #[test]
    fn index_enables_detection_events_and_supervisor_pruning_without_changing_counter_output() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.max_files = Some(250);
        let indexed = render_pipeline_with_features(
            &detector,
            &camera(),
            &output,
            &PipelineConfig::default(),
            false,
            true,
        )
        .unwrap();
        assert_eq!(indexed.matches("appsink name=metadata_sink").count(), 1);
        assert!(indexed.contains(
            "location=\"/tmp/detections with space/cam0/frame%08d.jpg\" \
             index=7 post-messages=true"
        ));
        assert!(!indexed.contains("max-files=250"));
        assert!(!indexed.contains("frame_pending"));
        assert!(!indexed.contains("shared-tensor-filter-key=\"pharus-detector\" latency=1"));
        assert!(!indexed.contains("name=frame_sink"));

        let background = render_pipeline_with_features(
            &detector,
            &camera(),
            &output,
            &PipelineConfig::default(),
            true,
            true,
        )
        .unwrap();
        assert_eq!(background.matches("appsink metadata_sink").count(), 0);
        assert_eq!(background.matches("appsink name=metadata_sink").count(), 1);
        assert!(background.contains("shared-tensor-filter-key=\"pharus-detector\" latency=1"));
        assert!(background.contains("name=frame_sink"));
        assert!(background.contains("post-messages=true"));
        assert!(!background.contains("max-files=250"));
    }

    #[test]
    fn stats_enable_native_latency_and_the_detection_appsink_without_changing_output() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.max_files = Some(250);
        let pipeline = render_pipeline_with_stats(
            &detector,
            &camera(),
            &output,
            &PipelineConfig::default(),
            true,
        )
        .unwrap();
        assert!(pipeline.contains("shared-tensor-filter-key=\"pharus-detector\" latency=1"));
        assert_eq!(pipeline.matches("appsink name=metadata_sink").count(), 1);
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame%08d.jpg\" \
             index=7 max-files=250 name=frame_sink"
        ));
        assert!(!pipeline.contains("post-messages"));
        assert!(!pipeline.contains("frame_pending"));
        assert!(pipeline.contains("multifilesink"));
    }

    #[test]
    fn stats_keep_one_appsink_when_metadata_filter_or_raw_frames_are_enabled() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.metadata = true;
        output.label_filter = vec!["person".to_string()];
        output.raw_frames = true;
        output.naming = NamingMode::Timestamp;
        let pipeline = render_pipeline_with_stats(
            &detector,
            &camera(),
            &output,
            &PipelineConfig::default(),
            true,
        )
        .unwrap();
        assert_eq!(pipeline.matches("appsink name=metadata_sink").count(), 1);
        assert!(pipeline.contains("latency=1"));
        assert!(pipeline.contains("post-messages=true"));
        assert!(pipeline.contains("frame_pending%08d.jpg"));
        assert!(pipeline.contains("frame_pending%08d_raw.jpg"));
        assert!(pipeline.contains("name=frame_sink"));
        assert!(pipeline.contains("name=raw_frame_sink"));
    }

    #[test]
    fn stats_without_a_rust_detection_decoder_keep_native_latency_and_skip_the_appsink() {
        let detector = detector("image_labeling", None, false, None);
        let pipeline = render_pipeline_with_stats(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            true,
        )
        .unwrap();
        assert!(pipeline.contains("latency=1"));
        assert!(!pipeline.contains("appsink"));
        assert!(!pipeline.contains("post-messages"));
        assert!(pipeline.contains("name=frame_sink"));
    }

    #[test]
    fn motion_disabled_renders_the_existing_pipelines_unchanged() {
        let detector = detector("yolov5", None, false, None);
        let baseline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        let motion = render_pipeline_with_features_and_motion(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            false,
            false,
            &MotionConfig::default(),
        )
        .unwrap();
        assert_eq!(motion, baseline);
        assert!(!motion.contains("motiongate"));

        let stats_baseline = render_pipeline_with_features(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            true,
            true,
        )
        .unwrap();
        let stats_motion = render_pipeline_with_features_and_motion(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            true,
            true,
            &MotionConfig::default(),
        )
        .unwrap();
        assert_eq!(stats_motion, stats_baseline);
        assert!(!stats_motion.contains("motiongate"));
    }

    #[test]
    fn ungated_detectors_stage_frames_and_add_a_detection_sink_for_rust_filtering() {
        let detector = detector("yolov5", None, false, None);
        let pipeline = render_pipeline_with_features(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            true,
            false,
        )
        .unwrap();
        assert_eq!(pipeline.matches("appsink name=metadata_sink").count(), 1);
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame_pending%08d.jpg\" \
             index=1 post-messages=true"
        ));
        assert!(!pipeline.contains("frame%08d.jpg\""));
        assert!(!pipeline.contains("max-files"));
    }

    #[test]
    fn compositor_output_is_forced_to_rgb_before_tensor_saving() {
        let detector = detector("yolov5", None, false, None);
        let pipeline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains(
            "compositor name=comp sink_0::zorder=1 sink_1::zorder=2 latency=100000000 \
             ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 max-size-time=0 \
             ! videoconvert n-threads=1 ! video/x-raw,format=RGB"
        ));
    }

    #[test]
    fn tracking_disabled_renders_existing_pipelines_unchanged_and_enabled_adds_only_the_appsink() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let baseline =
            render_pipeline(&detector, &camera(), &output(), &PipelineConfig::default()).unwrap();
        let disabled = render_pipeline_with_features_and_motion_and_tracking(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            false,
            false,
            &MotionConfig::default(),
            false,
        )
        .unwrap();
        assert_eq!(disabled, baseline);

        let tracking = render_pipeline_with_features_and_motion_and_tracking(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            false,
            false,
            &MotionConfig::default(),
            true,
        )
        .unwrap();
        assert_eq!(tracking.matches("appsink name=metadata_sink").count(), 1);
        assert!(!tracking.contains("post-messages"));
        assert!(!tracking.contains("frame_pending"));
        assert!(tracking.contains("tensor_if"));
        assert!(tracking.contains("frame%08d.jpg"));
        assert!(tracking.contains(" index=7"));
        assert_ne!(tracking, baseline);
    }

    #[test]
    fn tracking_with_motion_keeps_motiongate_score_gates_and_one_appsink() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let motion = MotionConfig {
            enabled: true,
            ..MotionConfig::default()
        };
        let pipeline = render_pipeline_with_features_and_motion_and_tracking(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            false,
            false,
            &motion,
            true,
        )
        .unwrap();
        assert_eq!(pipeline.matches("motiongate name=motion_gate").count(), 1);
        assert_eq!(pipeline.matches("appsink name=metadata_sink").count(), 1);
        assert!(pipeline.contains("scoregate name=score_gate"));
        assert!(pipeline.contains("tensor_mux name=mux"));
        assert!(!pipeline.contains("post-messages"));
    }

    #[test]
    fn motion_enabled_inserts_motiongate_before_tensor_filter() {
        let detector = detector("yolov5", None, false, None);
        let motion = MotionConfig {
            enabled: true,
            analysis_width: 32,
            analysis_height: 24,
            pixel_threshold: 12,
            min_changed_ratio: 0.05,
            hold_seconds: 1.5,
            evaluation_interval_ms: 250,
        };
        let pipeline = render_pipeline_with_features_and_motion(
            &detector,
            &camera(),
            &output(),
            &PipelineConfig::default(),
            false,
            false,
            &motion,
        )
        .unwrap();
        assert_eq!(pipeline.matches("motiongate name=motion_gate").count(), 1);
        assert!(pipeline.contains(
            "video/x-raw,framerate=2/1 ! motiongate name=motion_gate \
             analysis-width=32 analysis-height=24 pixel-threshold=12 \
             min-changed-ratio=0.05 hold-seconds=1.5 evaluation-interval-ms=250 \
             ! videoscale n-threads=1"
        ));
        let motion_position = pipeline.find("motiongate name=motion_gate").unwrap();
        let converter_position = pipeline.find("tensor_converter").unwrap();
        let filter_position = pipeline.find("tensor_filter name=detector").unwrap();
        assert!(motion_position < converter_position);
        assert!(converter_position < filter_position);
        assert!(pipeline.contains("tensor_mux name=mux !"));
        assert!(pipeline.contains("mux.sink_0"));
        assert!(pipeline.contains("mux.sink_1"));
        assert!(pipeline.contains("tensor_decoder mode=direct_video"));
        assert!(!pipeline.contains("tensor_if"));
        assert!(!pipeline.contains("tensor_demux"));
        assert!(!pipeline.contains("scoregate"));
        assert!(
            pipeline.contains("location=\"/tmp/detections with space/cam0/frame%08d.jpg\" index=7")
        );
    }

    #[test]
    fn motion_enabled_keeps_metadata_filter_stats_and_index_branches() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.metadata = true;
        output.label_filter = vec!["person".to_string()];
        output.raw_frames = true;
        output.naming = NamingMode::Timestamp;
        let motion = MotionConfig {
            enabled: true,
            ..MotionConfig::default()
        };
        let pipeline = render_pipeline_with_features_and_motion(
            &detector,
            &camera(),
            &output,
            &PipelineConfig::default(),
            true,
            true,
            &motion,
        )
        .unwrap();
        assert_eq!(pipeline.matches("appsink name=metadata_sink").count(), 1);
        assert!(pipeline.contains("latency=1"));
        assert!(pipeline.contains("shared-tensor-filter-key=\"pharus-detector\""));
        assert!(pipeline.contains(
            "tensor_mux name=mux ! scoregate name=score_gate score-tensor-index=3 threshold=0.6"
        ));
        assert!(pipeline.contains(
            "tensor_mux name=mux_raw ! scoregate name=score_gate_raw score-tensor-index=3 threshold=0.6"
        ));
        assert!(pipeline.contains("mux.sink_0"));
        assert!(pipeline.contains("mux.sink_1"));
        assert!(pipeline.contains("mux_raw.sink_0"));
        assert!(pipeline.contains("mux_raw.sink_1"));
        assert!(!pipeline.contains("tensor_if"));
        assert!(!pipeline.contains("tensor_demux"));
        assert!(pipeline.contains("frame_pending%08d.jpg"));
        assert!(pipeline.contains("frame_pending%08d_raw.jpg"));
        assert!(pipeline.contains("name=frame_sink"));
        assert!(pipeline.contains("name=raw_frame_sink"));
        assert!(pipeline.contains("post-messages=true"));
        let motion_position = pipeline.find("motiongate name=motion_gate").unwrap();
        let filter_position = pipeline.find("tensor_filter name=detector").unwrap();
        let metadata_position = pipeline.find("appsink name=metadata_sink").unwrap();
        assert!(motion_position < filter_position);
        assert!(filter_position < metadata_position);
    }

    #[test]
    fn motion_enabled_with_raw_frames_keeps_the_existing_raw_mux_path() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.raw_frames = true;
        let motion = MotionConfig {
            enabled: true,
            ..MotionConfig::default()
        };
        let pipeline = render_pipeline_with_features_and_motion(
            &detector,
            &camera(),
            &output,
            &PipelineConfig::default(),
            false,
            false,
            &motion,
        )
        .unwrap();
        assert!(pipeline.contains("mux.sink_0"));
        assert!(pipeline.contains("mux.sink_1"));
        assert!(pipeline.contains("mux_raw.sink_0"));
        assert!(pipeline.contains("mux_raw.sink_1"));
        assert!(!pipeline.contains("tensor_if"));
        assert!(!pipeline.contains("tensor_demux"));
        assert!(pipeline.contains("frame_pending%08d_raw.jpg"));
        let motion_position = pipeline.find("motiongate name=motion_gate").unwrap();
        let filter_position = pipeline.find("tensor_filter name=detector").unwrap();
        assert!(motion_position < filter_position);
    }

    #[test]
    fn metadata_adds_an_appsink_branch_without_gating() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.metadata = true;
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("appsink name=metadata_sink"));
        assert!(pipeline.contains("post-messages=true"));
        assert!(!pipeline.contains("tensor_if"));
    }

    #[test]
    fn timestamp_naming_uses_pending_files_and_post_messages() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.naming = NamingMode::Timestamp;
        output.max_files = Some(250);
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame_pending%08d.jpg\" \
             index=1 post-messages=true"
        ));
        assert!(!pipeline.contains("frame%08d.jpg"));
        assert!(!pipeline.contains("max-files"));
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
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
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
    fn label_filter_stages_frames_for_rust_filtering_in_counter_mode() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.label_filter = vec!["person".to_string()];
        output.max_files = Some(250);
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame_pending%08d.jpg\" \
             index=1 post-messages=true"
        ));
        assert!(!pipeline.contains("frame%08d.jpg"));
        assert!(!pipeline.contains("max-files"));
        assert!(pipeline.contains("appsink name=metadata_sink"));
        assert!(pipeline.contains("compared-value-option=0:0:0:0,2"));
        assert!(pipeline.contains("then-option=4"));
        assert!(pipeline.contains("option1=\"mobilenet-ssd-postprocess\""));
    }

    #[test]
    fn label_filter_with_metadata_uses_one_appsink_branch_in_both_modes() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.label_filter = vec!["person".to_string(), "car".to_string()];
        output.metadata = true;
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert_eq!(pipeline.matches("appsink name=metadata_sink").count(), 1);
        assert_eq!(pipeline.matches("multifilesink").count(), 1);
        assert!(pipeline.contains("frame_pending%08d.jpg"));
        assert!(!pipeline.contains("tensor_if"));

        output.naming = NamingMode::Timestamp;
        let timestamped =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert_eq!(timestamped.matches("appsink name=metadata_sink").count(), 1);
        assert!(timestamped.contains("frame_pending%08d.jpg"));
        assert!(timestamped.contains("index=1 post-messages=true"));
    }

    #[test]
    fn renaming_to_counter_never_overwrites_frames_or_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("frame00000007.jpg"), b"old").unwrap();
        fs::write(directory.path().join("frame00000008.json"), b"keep").unwrap();
        let source = directory.path().join("frame_pending00000001.jpg");
        fs::write(&source, b"new").unwrap();
        let mut next_index = 7;
        let target = rename_to_counter(&source, directory.path(), &mut next_index).unwrap();
        assert_eq!(next_index, 10);
        assert_eq!(target, directory.path().join("frame00000009.jpg"));
        assert_eq!(
            fs::read(directory.path().join("frame00000007.jpg")).unwrap(),
            b"old"
        );
        assert_eq!(
            fs::read(directory.path().join("frame00000008.json")).unwrap(),
            b"keep"
        );
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(!source.exists());
    }

    #[test]
    fn prune_ignores_pending_staging_frames_and_removes_kept_frames_with_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        let pending = directory.path().join("frame_pending00000001.jpg");
        fs::write(&pending, b"pending").unwrap();
        let old = write_frame(directory.path(), 2);
        fs::write(metadata_sidecar_path(&old), b"meta").unwrap();
        let kept = write_frame(directory.path(), 3);
        fs::write(metadata_sidecar_path(&kept), b"meta").unwrap();
        let removed = prune_camera_dir(directory.path(), Some(1), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 1);
        assert!(pending.exists());
        assert!(!old.exists());
        assert!(!metadata_sidecar_path(&old).exists());
        assert!(kept.exists());
        assert!(metadata_sidecar_path(&kept).exists());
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
    fn start_index_follows_the_highest_frame_number_and_ignores_timestamps() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("frame00000041.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame00000007.jpg"), b"x").unwrap();
        fs::write(directory.path().join("unrelated.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame0000009.jpg"), b"x").unwrap();
        write_timestamped(directory.path(), 1_700_000_000);
        assert_eq!(next_free_index(directory.path()).unwrap(), 42);
    }

    #[test]
    fn start_index_skips_an_orphaned_counter_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("frame00000001.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame00000050.json"), b"x").unwrap();
        write_timestamped(directory.path(), 1_700_000_000);
        assert_eq!(next_free_index(directory.path()).unwrap(), 51);
    }

    fn write_frame(directory: &Path, number: u64) -> PathBuf {
        let path = directory.join(format!("frame{number:08}.jpg"));
        fs::write(&path, b"x").unwrap();
        path
    }

    fn write_timestamped(directory: &Path, seconds_after_epoch: u64) -> PathBuf {
        let time = UNIX_EPOCH + Duration::from_secs(seconds_after_epoch);
        let path = directory.join(timestamped_frame_name(time));
        fs::write(&path, b"x").unwrap();
        path
    }

    fn set_modified(path: &Path, modified: SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn timestamp_names_use_utc_and_parse_back() {
        assert_eq!(
            timestamped_frame_name(UNIX_EPOCH),
            "frame_19700101T000000.000000000Z.jpg"
        );
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        assert_eq!(
            timestamped_frame_name(time),
            "frame_20231114T221320.123456789Z.jpg"
        );
        assert_eq!(
            parse_timestamped_frame_name(&timestamped_frame_name(time)),
            Some(time)
        );
        assert!(
            timestamped_frame_name(time + Duration::from_nanos(1)) > timestamped_frame_name(time)
        );
    }

    #[test]
    fn timestamp_parser_accepts_collision_suffixes_and_rejects_other_names() {
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        let name = timestamped_frame_name(time);
        let stem = name.strip_suffix(".jpg").unwrap();
        assert_eq!(
            parse_timestamped_frame_name(&format!("{stem}_7.jpg")),
            Some(time)
        );
        assert_eq!(
            parse_frame_name("frame00000001.jpg"),
            Some(FrameName::Counter(1))
        );
        assert_eq!(parse_timestamped_frame_name("frame00000001.jpg"), None);
        assert_eq!(
            parse_timestamped_frame_name("frame_pending00000001.jpg"),
            None
        );
        assert_eq!(
            parse_timestamped_frame_name("frame_20230230T000000.000000000Z.jpg"),
            None
        );
        assert_eq!(parse_timestamped_frame_name(&format!("{stem}_x.jpg")), None);
        assert_eq!(parse_frame_name("notes.txt"), None);
    }

    #[test]
    fn unique_timestamped_paths_avoid_existing_names() {
        let directory = tempfile::tempdir().unwrap();
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 42);
        let name = timestamped_frame_name(time);
        let stem = name.strip_suffix(".jpg").unwrap();
        assert_eq!(
            unique_timestamped_frame_path(directory.path(), time),
            directory.path().join(&name)
        );
        fs::write(directory.path().join(&name), b"old").unwrap();
        let second = unique_timestamped_frame_path(directory.path(), time);
        assert_eq!(
            second.file_name().unwrap().to_str().unwrap(),
            format!("{stem}_1.jpg")
        );
        fs::write(&second, b"old").unwrap();
        let third = unique_timestamped_frame_path(directory.path(), time);
        assert_eq!(
            third.file_name().unwrap().to_str().unwrap(),
            format!("{stem}_2.jpg")
        );
    }

    #[test]
    fn renaming_a_saved_frame_never_overwrites_an_existing_timestamp() {
        let directory = tempfile::tempdir().unwrap();
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 7);
        let base = timestamped_frame_path(directory.path(), time);
        fs::write(&base, b"old").unwrap();
        let source = directory.path().join("frame_pending00000001.jpg");
        fs::write(&source, b"new").unwrap();

        let target = rename_to_timestamped(&source, directory.path(), time).unwrap();
        assert_eq!(fs::read(&base).unwrap(), b"old");
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(!source.exists());
        assert_eq!(
            parse_timestamped_frame_name(target.file_name().unwrap().to_str().unwrap()),
            Some(time)
        );
    }

    #[test]
    fn renaming_a_saved_frame_skips_an_existing_sidecar_name() {
        let directory = tempfile::tempdir().unwrap();
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 7);
        let base = timestamped_frame_path(directory.path(), time);
        let base_sidecar = metadata_sidecar_path(&base);
        fs::write(&base_sidecar, b"keep").unwrap();
        let source = directory.path().join("frame_pending00000001.jpg");
        fs::write(&source, b"new").unwrap();

        let target = rename_to_timestamped(&source, directory.path(), time).unwrap();
        assert_eq!(fs::read(&base_sidecar).unwrap(), b"keep");
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let target_name = target.file_name().unwrap().to_str().unwrap();
        assert!(target_name.contains("_1.jpg"), "{target_name}");
        assert_eq!(parse_timestamped_frame_name(target_name), Some(time));
    }

    #[test]
    fn pending_files_are_removed_but_frames_and_unrelated_files_are_not() {
        let directory = tempfile::tempdir().unwrap();
        let pending = directory.path().join("frame_pending00000001.jpg");
        fs::write(&pending, b"x").unwrap();
        let frame = write_timestamped(directory.path(), 1_700_000_000);
        let unrelated = directory.path().join("notes.txt");
        fs::write(&unrelated, b"x").unwrap();

        let removed = remove_pending_frames(directory.path()).unwrap();
        assert_eq!(removed, 1);
        assert!(!pending.exists());
        assert!(frame.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn prune_caps_timestamp_named_frames_and_keeps_the_newest() {
        let directory = tempfile::tempdir().unwrap();
        for offset in 0..5 {
            write_timestamped(directory.path(), 1_700_000_000 + offset);
        }
        let removed = prune_camera_dir(directory.path(), Some(2), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 3);
        for offset in 0..3 {
            assert!(!directory
                .path()
                .join(timestamped_frame_name(
                    UNIX_EPOCH + Duration::from_secs(1_700_000_000 + offset)
                ))
                .exists());
        }
        for offset in 3..5 {
            assert!(directory
                .path()
                .join(timestamped_frame_name(
                    UNIX_EPOCH + Duration::from_secs(1_700_000_000 + offset)
                ))
                .exists());
        }
    }

    #[test]
    fn prune_uses_the_timestamp_name_for_retention() {
        let directory = tempfile::tempdir().unwrap();
        let old = write_timestamped(directory.path(), 1_600_000_000);
        let recent = write_timestamped(directory.path(), 1_700_000_000);
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_100);

        let removed = prune_camera_dir(directory.path(), None, Some(5), now).unwrap();
        assert_eq!(removed, 1);
        assert!(!old.exists());
        assert!(recent.exists());
    }

    #[test]
    fn prune_caps_counter_and_timestamp_names_together() {
        let directory = tempfile::tempdir().unwrap();
        let counter = write_frame(directory.path(), 7);
        set_modified(&counter, UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        let timestamp = write_timestamped(directory.path(), 1_700_000_100);

        let removed = prune_camera_dir(directory.path(), Some(1), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 1);
        assert!(!counter.exists());
        assert!(timestamp.exists());

        let directory = tempfile::tempdir().unwrap();
        let timestamp = write_timestamped(directory.path(), 1_700_000_000);
        let counter = write_frame(directory.path(), 8);
        set_modified(&counter, UNIX_EPOCH + Duration::from_secs(1_700_000_100));

        let removed = prune_camera_dir(directory.path(), Some(1), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 1);
        assert!(!timestamp.exists());
        assert!(counter.exists());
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
        let pending = directory.path().join("frame_pending00000001.jpg");
        fs::write(&pending, b"keep").unwrap();
        let invalid_timestamp = directory
            .path()
            .join("frame_20230230T000000.000000000Z.jpg");
        fs::write(&invalid_timestamp, b"keep").unwrap();
        write_frame(directory.path(), 1);

        let removed =
            prune_camera_dir(directory.path(), Some(1), Some(1), SystemTime::now()).unwrap();
        assert_eq!(removed, 0);
        assert!(unrelated.exists());
        assert!(pending.exists());
        assert!(invalid_timestamp.exists());
        assert!(directory.path().join("frame00000001.jpg").exists());
    }

    #[test]
    fn prune_removes_sidecars_with_their_frames_and_keeps_unrelated_json() {
        let directory = tempfile::tempdir().unwrap();
        for number in 1..=3 {
            let frame = write_frame(directory.path(), number);
            fs::write(metadata_sidecar_path(&frame), b"meta").unwrap();
        }
        let unrelated = directory.path().join("notes.json");
        fs::write(&unrelated, b"keep").unwrap();
        let orphan = directory.path().join("frame00000099.json");
        fs::write(&orphan, b"keep").unwrap();

        let removed = prune_camera_dir(directory.path(), Some(1), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 2);
        assert!(!directory.path().join("frame00000001.jpg").exists());
        assert!(!directory.path().join("frame00000001.json").exists());
        assert!(!directory.path().join("frame00000002.json").exists());
        assert!(directory.path().join("frame00000003.jpg").exists());
        assert!(directory.path().join("frame00000003.json").exists());
        assert!(unrelated.exists());
        assert!(orphan.exists());
    }

    #[test]
    fn prune_removes_sidecars_for_both_naming_styles_under_retention() {
        let directory = tempfile::tempdir().unwrap();
        let old_counter = write_frame(directory.path(), 1);
        let old_counter_sidecar = metadata_sidecar_path(&old_counter);
        fs::write(&old_counter_sidecar, b"meta").unwrap();
        let recent_counter = write_frame(directory.path(), 2);
        let recent_counter_sidecar = metadata_sidecar_path(&recent_counter);
        fs::write(&recent_counter_sidecar, b"meta").unwrap();
        let old_timestamp = write_timestamped(directory.path(), 1_600_000_000);
        let old_timestamp_sidecar = metadata_sidecar_path(&old_timestamp);
        fs::write(&old_timestamp_sidecar, b"meta").unwrap();
        let recent_timestamp = write_timestamped(directory.path(), 1_700_000_000);
        let recent_timestamp_sidecar = metadata_sidecar_path(&recent_timestamp);
        fs::write(&recent_timestamp_sidecar, b"meta").unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_100);
        set_modified(&old_counter, now - Duration::from_secs(30 * 24 * 60 * 60));

        let removed = prune_camera_dir(directory.path(), None, Some(5), now).unwrap();
        assert_eq!(removed, 2);
        assert!(!old_counter.exists());
        assert!(!old_counter_sidecar.exists());
        assert!(!old_timestamp.exists());
        assert!(!old_timestamp_sidecar.exists());
        assert!(recent_counter.exists());
        assert!(recent_counter_sidecar.exists());
        assert!(recent_timestamp.exists());
        assert!(recent_timestamp_sidecar.exists());
    }

    #[test]
    fn raw_frames_stage_annotated_and_raw_branches_with_the_native_gate() {
        let detector = detector("mobilenet-ssd-postprocess", Some([0, 1, 2, 3]), true, None);
        let mut output = output();
        output.raw_frames = true;
        output.max_files = Some(250);
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("videorate name=save_rate_raw drop-only=true"));
        assert!(pipeline.contains("mux.sink_2"));
        assert!(pipeline.contains("then-option=4,5"));
        assert!(pipeline.contains("tensor_demux name=demux tensorpick=0,1"));
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame_pending%08d.jpg\" \
             index=1 post-messages=true"
        ));
        assert!(pipeline.contains(
            "location=\"/tmp/detections with space/cam0/frame_pending%08d_raw.jpg\" \
             index=1 post-messages=true"
        ));
        assert!(pipeline.contains("compared-value-option=0:0:0:0,2"));
        assert!(!pipeline.contains("max-files"));
        assert!(!pipeline.contains("frame%08d.jpg"));
        let raw_branch_start = pipeline
            .find(
                "raw. ! queue leaky=downstream max-size-buffers=20 max-size-bytes=0 \
                 max-size-time=0 ! videorate name=save_rate_raw",
            )
            .expect("the raw save branch is missing");
        let raw_branch_end = pipeline[raw_branch_start..]
            .find("mux.sink_2")
            .map(|offset| raw_branch_start + offset)
            .expect("the raw save branch has no mux sink");
        let raw_branch = &pipeline[raw_branch_start..raw_branch_end];
        assert!(!raw_branch.contains("comp.sink"));
        assert!(!raw_branch.contains("compositor"));
    }

    #[test]
    fn raw_frames_without_a_score_gate_still_use_mux_and_demux() {
        let detector = detector("yolov5", None, false, None);
        let mut output = output();
        output.raw_frames = true;
        let pipeline =
            render_pipeline(&detector, &camera(), &output, &PipelineConfig::default()).unwrap();
        assert!(pipeline.contains("tensor_mux name=mux"));
        assert!(pipeline.contains("tensor_demux name=demux tensorpick=1,2"));
        assert!(!pipeline.contains("tensor_if"));
        assert!(pipeline.contains("mux.sink_2"));
        assert!(pipeline.contains("frame_pending%08d_raw.jpg"));
    }

    #[test]
    fn raw_frame_names_and_parse_helpers_round_trip() {
        assert_eq!(
            raw_frame_path(Path::new("/tmp/frame00000001.jpg")),
            PathBuf::from("/tmp/frame00000001_raw.jpg")
        );
        assert_eq!(
            parse_raw_frame_name("frame00000001_raw.jpg"),
            Some(FrameName::Counter(1))
        );
        assert_eq!(parse_frame_name("frame00000001_raw.jpg"), None);
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        let name = timestamped_frame_name(time);
        let stem = name.strip_suffix(".jpg").unwrap();
        let raw_name = format!("{stem}_raw.jpg");
        assert_eq!(
            parse_raw_frame_name(&raw_name),
            Some(FrameName::Timestamp(time))
        );
        assert_eq!(
            parse_raw_frame_name(&format!("{stem}_1_raw.jpg")),
            Some(FrameName::Timestamp(time))
        );
        assert_eq!(parse_raw_frame_name("frame_pending00000001_raw.jpg"), None);
        assert_eq!(parse_frame_name("notes_raw.jpg"), None);
    }

    #[test]
    fn start_index_skips_raw_counter_files_and_raw_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("frame00000001.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame00000012_raw.jpg"), b"x").unwrap();
        fs::write(directory.path().join("frame00000020_raw.json"), b"x").unwrap();
        assert_eq!(next_free_index(directory.path()).unwrap(), 21);
    }

    #[test]
    fn renaming_raw_pairs_to_counter_never_overwrites_and_advances_together() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("frame00000007.jpg"), b"old").unwrap();
        fs::write(directory.path().join("frame00000008_raw.jpg"), b"keep").unwrap();
        fs::write(directory.path().join("frame00000009_raw.json"), b"keep").unwrap();
        let annotated_source = directory.path().join("frame_pending00000001.jpg");
        let raw_source = directory.path().join("frame_pending00000001_raw.jpg");
        fs::write(&annotated_source, b"annotated").unwrap();
        fs::write(&raw_source, b"raw").unwrap();
        let mut next_index = 7;
        let (annotated, raw) = rename_to_counter_pair(
            &annotated_source,
            &raw_source,
            directory.path(),
            &mut next_index,
        )
        .unwrap();
        assert_eq!(next_index, 11);
        assert_eq!(annotated, directory.path().join("frame00000010.jpg"));
        assert_eq!(raw, directory.path().join("frame00000010_raw.jpg"));
        assert_eq!(fs::read(&annotated).unwrap(), b"annotated");
        assert_eq!(fs::read(&raw).unwrap(), b"raw");
        assert_eq!(
            fs::read(directory.path().join("frame00000007.jpg")).unwrap(),
            b"old"
        );
        assert_eq!(
            fs::read(directory.path().join("frame00000008_raw.jpg")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read(directory.path().join("frame00000009_raw.json")).unwrap(),
            b"keep"
        );
        assert!(!annotated_source.exists());
        assert!(!raw_source.exists());
    }

    #[test]
    fn renaming_raw_pairs_to_timestamp_skips_raw_sidecar_collisions() {
        let directory = tempfile::tempdir().unwrap();
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 9);
        let base = timestamped_frame_path(directory.path(), time);
        let base_raw_sidecar = metadata_sidecar_path(&raw_frame_path(&base));
        fs::write(&base_raw_sidecar, b"keep").unwrap();
        let annotated_source = directory.path().join("frame_pending00000001.jpg");
        let raw_source = directory.path().join("frame_pending00000001_raw.jpg");
        fs::write(&annotated_source, b"annotated").unwrap();
        fs::write(&raw_source, b"raw").unwrap();
        let (annotated, raw) =
            rename_to_timestamped_pair(&annotated_source, &raw_source, directory.path(), time)
                .unwrap();
        assert_eq!(raw, raw_frame_path(&annotated));
        assert!(annotated
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .contains("_1.jpg"));
        assert_eq!(fs::read(&base_raw_sidecar).unwrap(), b"keep");
        assert_eq!(fs::read(&annotated).unwrap(), b"annotated");
        assert_eq!(fs::read(&raw).unwrap(), b"raw");
    }

    #[test]
    fn pending_removal_covers_raw_staging_names() {
        let directory = tempfile::tempdir().unwrap();
        let pending = directory.path().join("frame_pending00000001.jpg");
        let raw_pending = directory.path().join("frame_pending00000001_raw.jpg");
        fs::write(&pending, b"x").unwrap();
        fs::write(&raw_pending, b"x").unwrap();
        let kept = write_frame(directory.path(), 1);
        let removed = remove_pending_frames(directory.path()).unwrap();
        assert_eq!(removed, 2);
        assert!(!pending.exists());
        assert!(!raw_pending.exists());
        assert!(kept.exists());
    }

    #[test]
    fn prune_caps_raw_pairs_and_removes_their_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        let old = write_frame(directory.path(), 1);
        let old_raw = raw_frame_path(&old);
        fs::write(&old_raw, b"raw").unwrap();
        fs::write(metadata_sidecar_path(&old), b"meta").unwrap();
        fs::write(metadata_sidecar_path(&old_raw), b"rawmeta").unwrap();
        let kept = write_frame(directory.path(), 2);
        let kept_raw = raw_frame_path(&kept);
        fs::write(&kept_raw, b"raw").unwrap();
        fs::write(metadata_sidecar_path(&kept), b"meta").unwrap();
        fs::write(metadata_sidecar_path(&kept_raw), b"rawmeta").unwrap();
        let pending = directory.path().join("frame_pending00000003_raw.jpg");
        fs::write(&pending, b"pending").unwrap();

        let removed = prune_camera_dir(directory.path(), Some(1), None, SystemTime::now()).unwrap();
        assert_eq!(removed, 1);
        assert!(!old.exists());
        assert!(!old_raw.exists());
        assert!(!metadata_sidecar_path(&old).exists());
        assert!(!metadata_sidecar_path(&old_raw).exists());
        assert!(kept.exists());
        assert!(kept_raw.exists());
        assert!(metadata_sidecar_path(&kept).exists());
        assert!(metadata_sidecar_path(&kept_raw).exists());
        assert!(pending.exists());
    }

    #[test]
    fn prune_removes_orphan_raw_frames_and_sidecars_under_retention() {
        let directory = tempfile::tempdir().unwrap();
        let orphan = directory.path().join("frame00000005_raw.jpg");
        fs::write(&orphan, b"raw").unwrap();
        let orphan_sidecar = metadata_sidecar_path(&orphan);
        fs::write(&orphan_sidecar, b"rawmeta").unwrap();
        let now = SystemTime::now();
        set_modified(&orphan, now - Duration::from_secs(10 * 24 * 60 * 60));

        let removed = prune_camera_dir(directory.path(), None, Some(5), now).unwrap();
        assert_eq!(removed, 1);
        assert!(!orphan.exists());
        assert!(!orphan_sidecar.exists());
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
            naming: NamingMode::Counter,
            start_index: 1,
            display: None,
            max_files: None,
            cooldown_seconds: None,
            metadata: false,
            label_filter: Vec::new(),
            raw_frames: false,
        };
        let config = PipelineConfig {
            compositor_latency_ms: 250,
        };
        let pipeline = render_pipeline(&detector(), &camera, &output, &config).unwrap();
        assert!(pipeline.contains("latency=250000000"));
    }
}
