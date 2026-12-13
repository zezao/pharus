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
use crate::model::ResolvedDetector;
use crate::pipeline::{
    next_free_index, prune_camera_dir, remove_pending_frames, rename_saved_frame, render_pipeline,
    DisplayTarget, OutputSpec, PipelineRunner,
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
        );
        runner.stop();
        drain_saved_frames(&runner, camera, output, &camera_dir);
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
) {
    if output.naming != NamingMode::Timestamp {
        return;
    }
    if let Err(error) = rename_saved_frame(message, camera_dir, SystemTime::now()) {
        eprintln!(
            "pharus[{}]: cannot rename saved frame: {error:#}",
            camera.id
        );
    }
}

fn drain_saved_frames(
    runner: &PipelineRunner,
    camera: &CameraConfig,
    output: &OutputConfig,
    camera_dir: &Path,
) {
    if output.naming != NamingMode::Timestamp {
        return;
    }
    while let Some(message) = runner.poll_message(Duration::ZERO) {
        if matches!(message.view(), gst::MessageView::Element(_)) {
            handle_saved_frame(&message, camera, output, camera_dir);
        }
    }
}

fn stream_until_stopped(
    runner: &PipelineRunner,
    camera: &CameraConfig,
    output: &OutputConfig,
    camera_dir: &Path,
    stall_timeout: Duration,
    shutdown: &AtomicBool,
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

        if let Some(message) = runner.poll_message(Duration::from_millis(250)) {
            match message.view() {
                gst::MessageView::Eos(_) => {
                    if camera.loop_ && camera.uri.starts_with("file://") {
                        if let Err(error) = runner.seek_to_start() {
                            return StopReason::Error(format!("{error:#}"));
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
                    handle_saved_frame(&message, camera, output, camera_dir);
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
