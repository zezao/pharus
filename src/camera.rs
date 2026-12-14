use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

use crate::config::{CameraConfig, DisplayMode, NamingMode, OutputConfig, PipelineConfig};
use crate::metadata::{write_metadata_sidecar, FrameMetadata, MetadataCollector};
use crate::model::ResolvedDetector;
use crate::pipeline::{
    next_free_index, prune_camera_dir, remove_pending_frames, rename_to_timestamped,
    render_pipeline, saved_frame, DisplayTarget, OutputSpec, PipelineRunner,
};

pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(60);
pub const CAP_PRUNE_INTERVAL: Duration = Duration::from_secs(1);
pub const RETENTION_PRUNE_INTERVAL: Duration = Duration::from_secs(60);

pub struct CameraTask {
    pub id: String,
    pub handle: JoinHandle<()>,
}

pub fn spawn_camera(
    camera: CameraConfig,
    detector: Arc<ResolvedDetector>,
    output: OutputConfig,
    pipeline_config: PipelineConfig,
    stall_timeout: Duration,
    shutdown: Arc<AtomicBool>,
) -> CameraTask {
    let id = camera.id.clone();
    let handle = thread::Builder::new()
        .name(format!("pharus-{id}"))
        .spawn(move || {
            let _ = gst::init();
            if let Err(error) = run_camera(
                &camera,
                &detector,
                &output,
                &pipeline_config,
                stall_timeout,
                &shutdown,
            ) {
                eprintln!("pharus[{}]: {error:#}", camera.id);
            }
        })
        .expect("cannot spawn a camera supervisor thread");
    CameraTask { id, handle }
}

fn run_camera(
    camera: &CameraConfig,
    detector: &ResolvedDetector,
    output: &OutputConfig,
    pipeline_config: &PipelineConfig,
    stall_timeout: Duration,
    shutdown: &AtomicBool,
) -> Result<()> {
    let mut backoff = INITIAL_BACKOFF;

    loop {
        if shutdown.load(Ordering::Relaxed) {
            return Ok(());
        }

        let camera_dir = output.root.join(&camera.id);
        fs::create_dir_all(&camera_dir)
            .with_context(|| format!("cannot create {}", camera_dir.display()))?;
        if output.naming == NamingMode::Timestamp {
            let removed = remove_pending_frames(&camera_dir)?;
            if removed > 0 {
                eprintln!(
                    "pharus[{}]: removed {removed} stale pending frame(s)",
                    camera.id
                );
            }
        }
        let removed = prune_camera_dir(
            &camera_dir,
            output.max_files_per_camera,
            output.retention_days,
            SystemTime::now(),
        )?;
        if removed > 0 {
            eprintln!("pharus[{}]: removed {removed} old frame(s)", camera.id);
        }
        let start_index = next_free_index(&camera_dir)?;
        let display = if output.display {
            Some(match output.display_mode {
                DisplayMode::Tiled => DisplayTarget::InterVideo(camera.id.clone()),
                DisplayMode::Windows => DisplayTarget::Sink(output.display_sink.clone()),
            })
        } else {
            None
        };
        let output_spec = OutputSpec {
            root: output.root.clone(),
            jpeg_quality: output.jpeg_quality,
            naming: output.naming,
            start_index,
            display,
            max_files: output.max_files_per_camera,
            cooldown_seconds: output.cooldown_seconds,
            metadata: output.metadata,
        };
        let description = render_pipeline(detector, camera, &output_spec, pipeline_config)?;

        match output.naming {
            NamingMode::Counter => {
                eprintln!(
                    "pharus[{}]: starting pipeline at frame {start_index}",
                    camera.id
                )
            }
            NamingMode::Timestamp => {
                eprintln!(
                    "pharus[{}]: starting pipeline with timestamp names",
                    camera.id
                )
            }
        }
        let runner = match PipelineRunner::build(&description) {
            Ok(runner) => runner,
            Err(error) => {
                eprintln!("pharus[{}]: cannot build pipeline: {error:#}", camera.id);
                if sleep_backoff(&mut backoff, shutdown) {
                    return Ok(());
                }
                continue;
            }
        };

        let mut metadata = if output.metadata {
            match MetadataCollector::new(&runner, detector, camera) {
                Ok(collector) => Some(collector),
                Err(error) => {
                    eprintln!(
                        "pharus[{}]: cannot prepare metadata collector: {error:#}",
                        camera.id
                    );
                    None
                }
            }
        } else {
            None
        };

        if let Err(error) = runner.play() {
            eprintln!("pharus[{}]: cannot start pipeline: {error:#}", camera.id);
            runner.stop();
            if sleep_backoff(&mut backoff, shutdown) {
                return Ok(());
            }
            continue;
        }

        let started = Instant::now();
        let reason = stream_until_stopped(
            &runner,
            camera,
            output,
            &camera_dir,
            stall_timeout,
            shutdown,
            metadata.as_mut(),
        );
        if let Some(collector) = metadata.as_mut() {
            collector.drain_available();
        }
        runner.stop();
        drain_saved_frames(&runner, camera, output, &camera_dir, metadata.as_mut());
        prune_frames(camera, &camera_dir, output);
        match &reason {
            StopReason::Error(error) => {
                eprintln!("pharus[{}]: pipeline stopped: {error}", camera.id)
            }
            other => eprintln!("pharus[{}]: pipeline stopped: {other:?}", camera.id),
        }

        match reason {
            StopReason::Eos if !camera.loop_ => return Ok(()),
            StopReason::Shutdown => return Ok(()),
            _ => {}
        }

        if started.elapsed() >= BACKOFF_RESET_AFTER {
            backoff = INITIAL_BACKOFF;
        }
        if sleep_backoff(&mut backoff, shutdown) {
            return Ok(());
        }
    }
}

fn prune_frames(camera: &CameraConfig, camera_dir: &Path, output: &OutputConfig) {
    match prune_camera_dir(
        camera_dir,
        output.max_files_per_camera,
        output.retention_days,
        SystemTime::now(),
    ) {
        Ok(0) => {}
        Ok(removed) => eprintln!("pharus[{}]: removed {removed} old frame(s)", camera.id),
        Err(error) => eprintln!("pharus[{}]: cleanup failed: {error:#}", camera.id),
    }
}

fn handle_saved_frame(
    message: &gst::Message,
    camera: &CameraConfig,
    output: &OutputConfig,
    camera_dir: &Path,
    metadata: Option<&mut MetadataCollector>,
) {
    if output.naming != NamingMode::Timestamp && !output.metadata {
        return;
    }
    let Some(saved) = saved_frame(message) else {
        return;
    };
    let now = SystemTime::now();
    let target = if output.naming == NamingMode::Timestamp {
        match rename_to_timestamped(&saved.filename, camera_dir, now) {
            Ok(target) => Some(target),
            Err(error) => {
                eprintln!(
                    "pharus[{}]: cannot rename saved frame: {error:#}",
                    camera.id
                );
                return;
            }
        }
    } else {
        None
    };
    if output.metadata {
        let detections = metadata
            .and_then(|collector| collector.take_for_pts(saved.timestamp_ns))
            .unwrap_or_else(|| {
                eprintln!(
                    "pharus[{}]: no detection metadata matched saved frame {}",
                    camera.id,
                    saved.filename.display()
                );
                Vec::new()
            });
        let jpeg_path = target.as_deref().unwrap_or(&saved.filename);
        let frame_metadata = FrameMetadata::new(
            camera.id.clone(),
            jpeg_path,
            now,
            camera.width,
            camera.height,
            detections,
        );
        if let Err(error) = write_metadata_sidecar(jpeg_path, &frame_metadata) {
            eprintln!(
                "pharus[{}]: cannot write metadata sidecar: {error:#}",
                camera.id
            );
        }
    }
}

fn drain_saved_frames(
    runner: &PipelineRunner,
    camera: &CameraConfig,
    output: &OutputConfig,
    camera_dir: &Path,
    mut metadata: Option<&mut MetadataCollector>,
) {
    if output.naming != NamingMode::Timestamp && !output.metadata {
        return;
    }
    while let Some(message) = runner.poll_message(Duration::ZERO) {
        if matches!(message.view(), gst::MessageView::Element(_)) {
            if let Some(collector) = metadata.as_mut() {
                collector.drain_available();
            }
            handle_saved_frame(
                &message,
                camera,
                output,
                camera_dir,
                metadata.as_deref_mut(),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_until_stopped(
    runner: &PipelineRunner,
    camera: &CameraConfig,
    output: &OutputConfig,
    camera_dir: &Path,
    stall_timeout: Duration,
    shutdown: &AtomicBool,
    mut metadata: Option<&mut MetadataCollector>,
) -> StopReason {
    let mut last_input = None;
    let mut last_input_change = Instant::now();
    let mut last_prune = Instant::now();
    let prune_interval = if output.max_files_per_camera.is_some() {
        CAP_PRUNE_INTERVAL
    } else {
        RETENTION_PRUNE_INTERVAL
    };

    loop {
        if shutdown.load(Ordering::Relaxed) {
            return StopReason::Shutdown;
        }

        if let Some(collector) = metadata.as_mut() {
            collector.drain_available();
        }

        if let Some(message) = runner.poll_message(Duration::from_millis(250)) {
            match message.view() {
                gst::MessageView::Eos(_) => {
                    if camera.loop_ && camera.uri.starts_with("file://") {
                        if let Err(error) = runner.seek_to_start() {
                            return StopReason::Error(format!("{error:#}"));
                        }
                        if let Some(collector) = metadata.as_mut() {
                            collector.clear();
                        }
                        last_input = None;
                        last_input_change = Instant::now();
                        continue;
                    }
                    return StopReason::Eos;
                }
                gst::MessageView::Error(message) => {
                    let error = message.error();
                    let detail = message
                        .debug()
                        .map(|debug| format!(" ({debug})"))
                        .unwrap_or_default();
                    return StopReason::Error(format!("{error}{detail}"));
                }
                gst::MessageView::Element(_) => {
                    if let Some(collector) = metadata.as_mut() {
                        collector.drain_available();
                    }
                    handle_saved_frame(
                        &message,
                        camera,
                        output,
                        camera_dir,
                        metadata.as_deref_mut(),
                    );
                }
                _ => {}
            }
        }

        if let Some(rate) = runner.pipeline().by_name("rate") {
            if let Some(count) = read_u64_property(&rate, "in") {
                if last_input != Some(count) {
                    last_input = Some(count);
                    last_input_change = Instant::now();
                } else if count > 0 && last_input_change.elapsed() >= stall_timeout {
                    return StopReason::Stalled;
                }
            }
        }

        if last_prune.elapsed() >= prune_interval {
            prune_frames(camera, camera_dir, output);
            last_prune = Instant::now();
        }
    }
}

fn read_u64_property(element: &gst::Element, name: &str) -> Option<u64> {
    let value = element.property_value(name);
    value
        .get::<u64>()
        .ok()
        .or_else(|| value.get::<u32>().ok().map(u64::from))
}

fn sleep_backoff(backoff: &mut Duration, shutdown: &AtomicBool) -> bool {
    let deadline = Instant::now() + *backoff;
    while Instant::now() < deadline {
        if shutdown.load(Ordering::Relaxed) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(250)));
    }
    *backoff = (*backoff * 2).min(MAX_BACKOFF);
    false
}

#[derive(Debug)]
enum StopReason {
    Eos,
    Stalled,
    Error(String),
    Shutdown,
}
