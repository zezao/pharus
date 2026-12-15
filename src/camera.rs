use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

use crate::config::{
    CameraConfig, DisplayMode, MotionConfig, NamingMode, OutputConfig, PipelineConfig,
    TrackingConfig, DEFAULT_STATS_INTERVAL_SECONDS,
};
use crate::events::{CameraState, DaemonEvent, EventPublisher, FrameRejectReason};
use crate::metadata::{
    requires_detection_filter, supports_detection_decoder, validate_tracking_detector,
    write_metadata_sidecar, Detection, FrameMetadata, LabelFilter, MetadataCollector,
};
use crate::model::ResolvedDetector;
use crate::pipeline::{
    next_free_index, prune_camera_dir_collect, remove_pending_frames, rename_to_counter,
    rename_to_counter_pair, rename_to_timestamped, rename_to_timestamped_pair,
    render_pipeline_with_features_and_motion_and_tracking, saved_frame, unix_time_ns,
    DisplayTarget, OutputSpec, PipelineRunner,
};
use crate::stats::{CameraStats, MotionTotals, StatsSample, StatsTracker};
use crate::tracking::{ObjectTracker, TrackEndReason};

const MAX_PENDING_PAIRS: usize = 256;

pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(60);
pub const CAP_PRUNE_INTERVAL: Duration = Duration::from_secs(1);
pub const RETENTION_PRUNE_INTERVAL: Duration = Duration::from_secs(60);
pub const DEFAULT_STATS_INTERVAL: Duration = Duration::from_secs(DEFAULT_STATS_INTERVAL_SECONDS);
pub const METRICS_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

pub struct CameraTask {
    pub id: String,
    pub handle: JoinHandle<()>,
}

#[derive(Debug, Clone, Default)]
pub struct CameraRuntimeOptions {
    pub stats_interval: Option<Duration>,
    pub events: Option<EventPublisher>,
    pub metrics_enabled: bool,
    pub motion: MotionConfig,
    pub tracking: TrackingConfig,
}

pub fn spawn_camera(
    camera: CameraConfig,
    detector: Arc<ResolvedDetector>,
    output: OutputConfig,
    pipeline_config: PipelineConfig,
    stall_timeout: Duration,
    shutdown: Arc<AtomicBool>,
) -> CameraTask {
    spawn_camera_with_stats(
        camera,
        detector,
        output,
        pipeline_config,
        stall_timeout,
        Some(DEFAULT_STATS_INTERVAL),
        shutdown,
    )
}

pub fn spawn_camera_with_stats(
    camera: CameraConfig,
    detector: Arc<ResolvedDetector>,
    output: OutputConfig,
    pipeline_config: PipelineConfig,
    stall_timeout: Duration,
    stats_interval: Option<Duration>,
    shutdown: Arc<AtomicBool>,
) -> CameraTask {
    spawn_camera_with_options(
        camera,
        detector,
        output,
        pipeline_config,
        stall_timeout,
        shutdown,
        CameraRuntimeOptions {
            stats_interval,
            events: None,
            metrics_enabled: false,
            motion: MotionConfig::default(),
            tracking: TrackingConfig::default(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_camera_with_options(
    camera: CameraConfig,
    detector: Arc<ResolvedDetector>,
    output: OutputConfig,
    pipeline_config: PipelineConfig,
    stall_timeout: Duration,
    shutdown: Arc<AtomicBool>,
    options: CameraRuntimeOptions,
) -> CameraTask {
    spawn_camera_with_options_and_index(
        camera,
        detector,
        output,
        pipeline_config,
        stall_timeout,
        shutdown,
        options,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_camera_with_options_and_index(
    camera: CameraConfig,
    detector: Arc<ResolvedDetector>,
    output: OutputConfig,
    pipeline_config: PipelineConfig,
    stall_timeout: Duration,
    shutdown: Arc<AtomicBool>,
    options: CameraRuntimeOptions,
    index_enabled: bool,
) -> CameraTask {
    let id = camera.id.clone();
    let handle = thread::Builder::new()
        .name(format!("pharus-{id}"))
        .spawn(move || {
            let _ = gst::init();
            let events = options.events.clone();
            if let Err(error) = run_camera(
                &camera,
                &detector,
                &output,
                &pipeline_config,
                stall_timeout,
                &options,
                index_enabled,
                &shutdown,
            ) {
                let message = format!("{error:#}");
                emit(
                    events.as_ref(),
                    DaemonEvent::Error {
                        camera_id: Some(camera.id.clone()),
                        message: message.clone(),
                    },
                );
                emit_camera_state(
                    events.as_ref(),
                    &camera.id,
                    CameraState::Stopped,
                    Some(message.clone()),
                );
                eprintln!("pharus[{}]: {error:#}", camera.id);
            }
        })
        .expect("cannot spawn a camera supervisor thread");
    CameraTask { id, handle }
}

#[allow(clippy::too_many_arguments)]
fn run_camera(
    camera: &CameraConfig,
    detector: &ResolvedDetector,
    output: &OutputConfig,
    pipeline_config: &PipelineConfig,
    stall_timeout: Duration,
    options: &CameraRuntimeOptions,
    index_enabled: bool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let mut backoff = INITIAL_BACKOFF;
    let stats_logging = options.stats_interval.is_some();
    let collect_stats = stats_logging || options.metrics_enabled;
    let metrics_enabled = options.metrics_enabled;
    let events = options.events.as_ref();
    let stats_detector_supported = supports_detection_decoder(detector);
    let mut stats = StatsTracker::new();
    let label_filter = LabelFilter::resolve(detector, &output.label_filter)?;
    let tracking_enabled = options.tracking.enabled;
    let detection_filter = requires_detection_filter(detector)
        && (output.metadata
            || !output.label_filter.is_empty()
            || collect_stats
            || index_enabled
            || tracking_enabled);
    if tracking_enabled {
        validate_tracking_detector(detector)?;
    }
    let mut tracker = if tracking_enabled {
        Some(
            ObjectTracker::new(options.tracking.clone()).with_context(|| {
                format!("cannot initialize object tracking for camera {}", camera.id)
            })?,
        )
    } else {
        None
    };

    loop {
        if shutdown.load(Ordering::Relaxed) {
            emit_camera_state(
                events,
                &camera.id,
                CameraState::Stopped,
                Some("Shutdown".to_string()),
            );
            return Ok(());
        }
        emit_camera_state(events, &camera.id, CameraState::Starting, None);

        let camera_dir = output.root.join(&camera.id);
        fs::create_dir_all(&camera_dir)
            .with_context(|| format!("cannot create {}", camera_dir.display()))?;
        if output.naming == NamingMode::Timestamp
            || label_filter.is_some()
            || output.raw_frames
            || detection_filter
        {
            let removed = remove_pending_frames(&camera_dir)?;
            if removed > 0 {
                eprintln!(
                    "pharus[{}]: removed {removed} stale pending frame(s)",
                    camera.id
                );
            }
        }
        let removed = prune_frames(camera, &camera_dir, output, events, index_enabled)?;
        if removed > 0 {
            stats.record_pruned(removed);
            if collect_stats {
                publish_stats_update(events, &camera.id, stats.totals());
            }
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
            label_filter: output.label_filter.clone(),
            raw_frames: output.raw_frames,
        };
        let description = render_pipeline_with_features_and_motion_and_tracking(
            detector,
            camera,
            &output_spec,
            pipeline_config,
            collect_stats,
            index_enabled,
            &options.motion,
            tracking_enabled,
        )?;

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
                let message = format!("{error:#}");
                eprintln!("pharus[{}]: cannot build pipeline: {message}", camera.id);
                emit(
                    events,
                    DaemonEvent::Error {
                        camera_id: Some(camera.id.clone()),
                        message: message.clone(),
                    },
                );
                emit_camera_state(
                    events,
                    &camera.id,
                    CameraState::Restarting,
                    Some(format!("cannot build pipeline: {message}")),
                );
                if sleep_backoff(&mut backoff, shutdown) {
                    emit_camera_state(
                        events,
                        &camera.id,
                        CameraState::Stopped,
                        Some("Shutdown".to_string()),
                    );
                    return Ok(());
                }
                continue;
            }
        };

        let needs_detections = output.metadata
            || label_filter.is_some()
            || index_enabled
            || tracking_enabled
            || detection_filter;
        let collect_detections = needs_detections || (collect_stats && stats_detector_supported);
        let mut metadata = if collect_detections {
            match MetadataCollector::new(&runner, detector, camera) {
                Ok(collector) => Some(collector),
                Err(error) => {
                    if label_filter.is_some() {
                        runner.stop();
                        return Err(error).with_context(|| {
                            format!("cannot prepare label filter for camera {}", camera.id)
                        });
                    }
                    if detection_filter {
                        runner.stop();
                        return Err(error).with_context(|| {
                            format!("cannot prepare detection filter for camera {}", camera.id)
                        });
                    }
                    if index_enabled {
                        runner.stop();
                        return Err(error).with_context(|| {
                            format!("cannot prepare index collector for camera {}", camera.id)
                        });
                    }
                    if tracking_enabled {
                        runner.stop();
                        return Err(error).with_context(|| {
                            format!("cannot prepare tracker for camera {}", camera.id)
                        });
                    }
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
        if let Some(collector) = metadata.as_mut() {
            if let Some(active_tracker) = tracker.take() {
                collector.attach_tracking(active_tracker, options.events.clone());
            }
        }

        stats.begin_pipeline();
        if let Err(error) = runner.play() {
            let message = format!("{error:#}");
            eprintln!("pharus[{}]: cannot start pipeline: {message}", camera.id);
            emit(
                events,
                DaemonEvent::Error {
                    camera_id: Some(camera.id.clone()),
                    message: message.clone(),
                },
            );
            emit_camera_state(
                events,
                &camera.id,
                CameraState::Restarting,
                Some(format!("cannot start pipeline: {message}")),
            );
            if let Some(collector) = metadata.as_mut() {
                tracker = collector.take_tracker();
            }
            runner.stop();
            if sleep_backoff(&mut backoff, shutdown) {
                emit_camera_state(
                    events,
                    &camera.id,
                    CameraState::Stopped,
                    Some("Shutdown".to_string()),
                );
                return Ok(());
            }
            continue;
        }
        emit_camera_state(events, &camera.id, CameraState::Streaming, None);

        let started = Instant::now();
        let mut handler = SavedFrameHandler {
            camera,
            output,
            camera_dir: &camera_dir,
            label_filter: label_filter.as_ref(),
            detection_filter,
            index_enabled,
            next_counter: start_index,
            pending: BTreeMap::new(),
            saved: 0,
            rejected: 0,
            events: options.events.clone(),
        };
        let reason = stream_until_stopped(
            &runner,
            &mut handler,
            stall_timeout,
            shutdown,
            metadata.as_mut(),
            &mut stats,
            options.stats_interval,
            collect_stats,
            metrics_enabled,
            events,
        );
        if let Some(collector) = metadata.as_mut() {
            collector.drain_available();
        }
        if collect_stats {
            observe_stats(&runner, &handler, metadata.as_ref(), &mut stats);
            publish_stats_update(events, &camera.id, stats.totals());
        }
        runner.stop();
        drain_saved_frames(&runner, &mut handler, metadata.as_mut());
        if let Some(collector) = metadata.as_mut() {
            collector.drain_available();
        }
        let end_reason = match &reason {
            StopReason::Eos | StopReason::Shutdown => TrackEndReason::Stopped,
            StopReason::Stalled | StopReason::Error(_) => TrackEndReason::Reset,
        };
        if let Some(collector) = metadata.as_mut() {
            collector.finish_tracking(end_reason);
        }
        let pruned = prune_frames_best_effort(camera, &camera_dir, output, events, index_enabled);
        stats.record_pruned(pruned);
        if collect_stats {
            observe_stats(&runner, &handler, metadata.as_ref(), &mut stats);
            publish_stats_update(events, &camera.id, stats.totals());
            if stats_logging {
                eprintln!("{}", stats.totals().format_log(&camera.id));
            }
            publish_stats_summary(events, &camera.id, stats.totals(), true);
        }
        if let Some(collector) = metadata.as_mut() {
            tracker = collector.take_tracker();
        }
        let reason_text = reason.describe();
        match &reason {
            StopReason::Error(error) => {
                emit(
                    events,
                    DaemonEvent::Error {
                        camera_id: Some(camera.id.clone()),
                        message: error.clone(),
                    },
                );
                eprintln!("pharus[{}]: pipeline stopped: {error}", camera.id)
            }
            other => eprintln!("pharus[{}]: pipeline stopped: {other:?}", camera.id),
        }
        emit_camera_state(
            events,
            &camera.id,
            CameraState::Stopped,
            Some(reason_text.clone()),
        );

        match reason {
            StopReason::Eos if !camera.loop_ => return Ok(()),
            StopReason::Shutdown => return Ok(()),
            _ => {}
        }
        emit_camera_state(
            events,
            &camera.id,
            CameraState::Restarting,
            Some(reason_text),
        );

        if started.elapsed() >= BACKOFF_RESET_AFTER {
            backoff = INITIAL_BACKOFF;
        }
        if sleep_backoff(&mut backoff, shutdown) {
            emit_camera_state(
                events,
                &camera.id,
                CameraState::Stopped,
                Some("Shutdown".to_string()),
            );
            return Ok(());
        }
    }
}

fn prune_frames(
    camera: &CameraConfig,
    camera_dir: &Path,
    output: &OutputConfig,
    events: Option<&EventPublisher>,
    index_enabled: bool,
) -> Result<usize> {
    let removed = prune_camera_dir_collect(
        camera_dir,
        output.max_files_per_camera,
        output.retention_days,
        SystemTime::now(),
    )?;
    let count = removed.len();
    if count > 0 {
        eprintln!("pharus[{}]: removed {count} old frame(s)", camera.id);
        if index_enabled {
            for path in &removed {
                if let Some(filename) = path.file_name().and_then(|name| name.to_str()) {
                    emit(
                        events,
                        DaemonEvent::FramePruned {
                            camera_id: camera.id.clone(),
                            filename: filename.to_string(),
                        },
                    );
                }
            }
        }
    }
    Ok(count)
}

fn prune_frames_best_effort(
    camera: &CameraConfig,
    camera_dir: &Path,
    output: &OutputConfig,
    events: Option<&EventPublisher>,
    index_enabled: bool,
) -> usize {
    match prune_frames(camera, camera_dir, output, events, index_enabled) {
        Ok(count) => count,
        Err(error) => {
            eprintln!("pharus[{}]: cleanup failed: {error:#}", camera.id);
            0
        }
    }
}

struct PendingFrame {
    annotated: Option<PathBuf>,
    raw: Option<PathBuf>,
}

struct SavedFrameHandler<'a> {
    camera: &'a CameraConfig,
    output: &'a OutputConfig,
    camera_dir: &'a Path,
    label_filter: Option<&'a LabelFilter>,
    detection_filter: bool,
    index_enabled: bool,
    next_counter: u64,
    pending: BTreeMap<u64, PendingFrame>,
    saved: u64,
    rejected: u64,
    events: Option<EventPublisher>,
}

impl SavedFrameHandler<'_> {
    fn needs_messages(&self) -> bool {
        self.output.naming == NamingMode::Timestamp
            || self.output.metadata
            || self.label_filter.is_some()
            || self.detection_filter
            || self.output.raw_frames
            || self.index_enabled
    }

    fn discard_file(&self, path: &Path) {
        if let Err(error) = fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "pharus[{}]: cannot discard frame {}: {error:#}",
                    self.camera.id,
                    path.display()
                );
            }
        }
    }

    fn discard_pending_frame(&self, frame: PendingFrame) {
        if let Some(path) = frame.annotated.as_deref() {
            self.discard_file(path);
        }
        if let Some(path) = frame.raw.as_deref() {
            self.discard_file(path);
        }
    }

    fn reset_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        for (_, frame) in pending {
            if frame.annotated.is_some() || frame.raw.is_some() {
                self.rejected = self.rejected.saturating_add(1);
                emit(
                    self.events.as_ref(),
                    DaemonEvent::FrameRejected {
                        camera_id: self.camera.id.clone(),
                        reason: FrameRejectReason::PendingDiscarded,
                    },
                );
            }
            self.discard_pending_frame(frame);
        }
    }

    fn record_rename_failure(&mut self, error: &anyhow::Error) {
        self.rejected = self.rejected.saturating_add(1);
        let message = format!("{error:#}");
        emit(
            self.events.as_ref(),
            DaemonEvent::FrameRejected {
                camera_id: self.camera.id.clone(),
                reason: FrameRejectReason::RenameFailed,
            },
        );
        emit(
            self.events.as_ref(),
            DaemonEvent::Error {
                camera_id: Some(self.camera.id.clone()),
                message: message.clone(),
            },
        );
        eprintln!(
            "pharus[{}]: cannot rename saved frame: {message}",
            self.camera.id
        );
    }

    fn handle(&mut self, message: &gst::Message, metadata: Option<&mut MetadataCollector>) {
        if !self.needs_messages() {
            return;
        }
        let Some(saved) = saved_frame(message) else {
            return;
        };
        if self.output.raw_frames {
            let pts_ns = saved.timestamp_ns;
            let is_raw = saved
                .filename
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("_raw.jpg"));
            let entry = self.pending.entry(pts_ns).or_insert_with(|| PendingFrame {
                annotated: None,
                raw: None,
            });
            if is_raw {
                entry.raw = Some(saved.filename);
            } else {
                entry.annotated = Some(saved.filename);
            }
            while self.pending.len() > MAX_PENDING_PAIRS {
                let Some((_, oldest)) = self.pending.pop_first() else {
                    break;
                };
                self.discard_pending_frame(oldest);
            }
            let complete = self
                .pending
                .get(&pts_ns)
                .is_some_and(|frame| frame.annotated.is_some() && frame.raw.is_some());
            if !complete {
                return;
            }
            let frame = self.pending.remove(&pts_ns).expect("pending frame exists");
            self.process_frame(
                frame.annotated.expect("annotated pending frame exists"),
                frame.raw,
                pts_ns,
                metadata,
            );
        } else {
            self.process_frame(saved.filename, None, saved.timestamp_ns, metadata);
        }
    }

    fn process_frame(
        &mut self,
        annotated_source: PathBuf,
        raw_source: Option<PathBuf>,
        pts_ns: u64,
        mut metadata: Option<&mut MetadataCollector>,
    ) {
        let now = SystemTime::now();
        let needs_detections = self.output.metadata
            || self.label_filter.is_some()
            || self.index_enabled
            || self.detection_filter;
        let detections = if needs_detections {
            match metadata
                .as_mut()
                .and_then(|collector| collector.take_for_pts(pts_ns))
            {
                Some(detections) => detections,
                None => {
                    eprintln!(
                        "pharus[{}]: no detection metadata matched saved frame {}",
                        self.camera.id,
                        annotated_source.display()
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        if self.detection_filter && detections.is_empty() {
            self.rejected = self.rejected.saturating_add(1);
            emit(
                self.events.as_ref(),
                DaemonEvent::FrameRejected {
                    camera_id: self.camera.id.clone(),
                    reason: FrameRejectReason::NoDetections,
                },
            );
            self.discard_file(&annotated_source);
            if let Some(raw) = raw_source.as_deref() {
                self.discard_file(raw);
            }
            return;
        }

        if let Some(filter) = self.label_filter {
            if !filter.matches(&detections) {
                self.rejected = self.rejected.saturating_add(1);
                emit(
                    self.events.as_ref(),
                    DaemonEvent::FrameRejected {
                        camera_id: self.camera.id.clone(),
                        reason: FrameRejectReason::LabelFilter,
                    },
                );
                self.discard_file(&annotated_source);
                if let Some(raw) = raw_source.as_deref() {
                    self.discard_file(raw);
                }
                return;
            }
        }

        let (jpeg_path, raw_path) = if let Some(raw_source) = raw_source.as_deref() {
            let renamed = match self.output.naming {
                NamingMode::Timestamp => {
                    rename_to_timestamped_pair(&annotated_source, raw_source, self.camera_dir, now)
                }
                NamingMode::Counter => rename_to_counter_pair(
                    &annotated_source,
                    raw_source,
                    self.camera_dir,
                    &mut self.next_counter,
                ),
            };
            match renamed {
                Ok((annotated, raw)) => (annotated, Some(raw)),
                Err(error) => {
                    self.record_rename_failure(&error);
                    return;
                }
            }
        } else {
            let staging = self.output.naming == NamingMode::Timestamp
                || self.label_filter.is_some()
                || self.detection_filter;
            let target = match self.output.naming {
                NamingMode::Timestamp => {
                    match rename_to_timestamped(&annotated_source, self.camera_dir, now) {
                        Ok(target) => Some(target),
                        Err(error) => {
                            self.record_rename_failure(&error);
                            return;
                        }
                    }
                }
                NamingMode::Counter if staging => {
                    match rename_to_counter(
                        &annotated_source,
                        self.camera_dir,
                        &mut self.next_counter,
                    ) {
                        Ok(target) => Some(target),
                        Err(error) => {
                            self.record_rename_failure(&error);
                            return;
                        }
                    }
                }
                NamingMode::Counter => None,
            };
            (target.unwrap_or(annotated_source), None)
        };

        self.saved = self.saved.saturating_add(1);
        let event_detections = detections.clone();
        if self.output.metadata {
            let raw_sidecar_detections = raw_path.as_ref().map(|_| detections.clone());
            self.write_sidecar(&jpeg_path, now, detections);
            if let (Some(raw_path), Some(raw_detections)) =
                (raw_path.as_ref(), raw_sidecar_detections)
            {
                self.write_sidecar(raw_path, now, raw_detections);
            }
        }
        let filename = jpeg_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let raw_filename = raw_path
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .map(str::to_string);
        emit(
            self.events.as_ref(),
            DaemonEvent::FrameSaved {
                camera_id: self.camera.id.clone(),
                filename,
                raw_filename,
                timestamp_unix_ns: unix_time_ns(now),
                width: self.camera.width,
                height: self.camera.height,
                detections: event_detections,
            },
        );
    }

    fn write_sidecar(&self, jpeg_path: &Path, now: SystemTime, detections: Vec<Detection>) {
        let frame_metadata = FrameMetadata::new(
            self.camera.id.clone(),
            jpeg_path,
            now,
            self.camera.width,
            self.camera.height,
            detections,
        );
        if let Err(error) = write_metadata_sidecar(jpeg_path, &frame_metadata) {
            let message = format!("{error:#}");
            emit(
                self.events.as_ref(),
                DaemonEvent::Error {
                    camera_id: Some(self.camera.id.clone()),
                    message: message.clone(),
                },
            );
            eprintln!(
                "pharus[{}]: cannot write metadata sidecar: {message}",
                self.camera.id
            );
        }
    }
}

fn drain_saved_frames(
    runner: &PipelineRunner,
    handler: &mut SavedFrameHandler<'_>,
    mut metadata: Option<&mut MetadataCollector>,
) {
    if !handler.needs_messages() {
        return;
    }
    while let Some(message) = runner.poll_message(Duration::ZERO) {
        if matches!(message.view(), gst::MessageView::Element(_)) {
            if let Some(collector) = metadata.as_mut() {
                collector.drain_available();
            }
            handler.handle(&message, metadata.as_deref_mut());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_until_stopped(
    runner: &PipelineRunner,
    handler: &mut SavedFrameHandler<'_>,
    stall_timeout: Duration,
    shutdown: &AtomicBool,
    mut metadata: Option<&mut MetadataCollector>,
    stats: &mut StatsTracker,
    stats_interval: Option<Duration>,
    collect_stats: bool,
    metrics_enabled: bool,
    events: Option<&EventPublisher>,
) -> StopReason {
    let mut last_input = None;
    let mut last_input_change = Instant::now();
    let mut last_prune = Instant::now();
    let mut last_stats = Instant::now();
    let mut last_metrics = Instant::now();
    let prune_interval = if handler.output.max_files_per_camera.is_some() {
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
                    if handler.camera.loop_ && handler.camera.uri.starts_with("file://") {
                        if let Err(error) = runner.seek_to_start() {
                            return StopReason::Error(format!("{error:#}"));
                        }
                        if let Some(collector) = metadata.as_mut() {
                            collector.finish_tracking(TrackEndReason::Reset);
                            collector.clear();
                        }
                        handler.reset_pending();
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
                    handler.handle(&message, metadata.as_deref_mut());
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
            let removed = prune_frames_best_effort(
                handler.camera,
                handler.camera_dir,
                handler.output,
                handler.events.as_ref(),
                handler.index_enabled,
            );
            stats.record_pruned(removed);
            if removed > 0 && collect_stats {
                publish_stats_update(events, &handler.camera.id, stats.totals());
            }
            last_prune = Instant::now();
        }

        let log_due = stats_interval.is_some_and(|interval| last_stats.elapsed() >= interval);
        let metrics_due = metrics_enabled && last_metrics.elapsed() >= METRICS_SAMPLE_INTERVAL;
        if log_due || metrics_due {
            if collect_stats {
                observe_stats(runner, handler, metadata.as_deref(), stats);
                publish_stats_update(events, &handler.camera.id, stats.totals());
            }
            if log_due {
                eprintln!("{}", stats.totals().format_log(&handler.camera.id));
                publish_stats_summary(events, &handler.camera.id, stats.totals(), false);
                last_stats = Instant::now();
            }
            if metrics_due {
                last_metrics = Instant::now();
            }
        }
    }
}

fn emit(events: Option<&EventPublisher>, event: DaemonEvent) {
    if let Some(events) = events {
        let _ = events.try_send(event);
    }
}

fn emit_camera_state(
    events: Option<&EventPublisher>,
    camera_id: &str,
    state: CameraState,
    reason: Option<String>,
) {
    emit(
        events,
        DaemonEvent::CameraState {
            camera_id: camera_id.to_string(),
            state,
            reason,
        },
    );
}

fn publish_stats_update(events: Option<&EventPublisher>, camera_id: &str, stats: &CameraStats) {
    let Some(events) = events else {
        return;
    };
    let _ = events.try_send(DaemonEvent::StatsUpdate {
        camera_id: camera_id.to_string(),
        stats: stats.clone(),
    });
    if let Some(detections) = stats.detections {
        let _ = events.try_send(DaemonEvent::DetectionUpdate {
            camera_id: camera_id.to_string(),
            detections,
        });
    }
}

fn publish_stats_summary(
    events: Option<&EventPublisher>,
    camera_id: &str,
    stats: &CameraStats,
    final_update: bool,
) {
    emit(
        events,
        DaemonEvent::StatsSummary {
            camera_id: camera_id.to_string(),
            stats: stats.clone(),
            final_update,
        },
    );
}

fn observe_stats(
    runner: &PipelineRunner,
    handler: &SavedFrameHandler<'_>,
    metadata: Option<&MetadataCollector>,
    stats: &mut StatsTracker,
) {
    stats.observe(&collect_stats_sample(runner, handler, metadata));
}

fn collect_stats_sample(
    runner: &PipelineRunner,
    handler: &SavedFrameHandler<'_>,
    metadata: Option<&MetadataCollector>,
) -> StatsSample {
    let pipeline = runner.pipeline();
    let mut sample = StatsSample::default();
    if let Some(rate) = pipeline.by_name("rate") {
        sample.frames_in = read_u64_property(&rate, "in").unwrap_or(0);
        sample.frames_out = read_u64_property(&rate, "out").unwrap_or(0);
        sample.detect_dropped = read_u64_property(&rate, "drop").unwrap_or(0);
    }
    if let Some(save_rate) = pipeline.by_name("save_rate") {
        sample.save_dropped = read_u64_property(&save_rate, "drop").unwrap_or(0);
    }
    sample.handler_saved = handler.saved;
    sample.handler_rejected = handler.rejected;
    sample.use_handler_saved = handler.needs_messages();
    if let Some(sink) = pipeline.by_name("frame_sink") {
        sample.sink_rendered = read_sink_rendered(&sink);
    }
    if let Some(collector) = metadata {
        sample.detections = Some(collector.totals());
        if let Some(tracking) = collector.tracking_totals() {
            sample.tracking = Some(tracking);
        }
    }
    if let Some(gate) = pipeline.by_name("motion_gate") {
        sample.motion = Some(MotionTotals {
            evaluated: read_u64_property(&gate, "evaluated-frames").unwrap_or(0),
            triggered: read_u64_property(&gate, "triggered-frames").unwrap_or(0),
            skipped: read_u64_property(&gate, "skipped-frames").unwrap_or(0),
        });
    }
    if let Some(detector) = pipeline.by_name("detector") {
        sample.latency_us = read_i32_property(&detector, "latency");
    }
    sample.queue_max = read_queue_max(pipeline);
    sample
}

fn read_sink_rendered(element: &gst::Element) -> u64 {
    let value = element.property_value("stats");
    value
        .get::<gst::Structure>()
        .ok()
        .and_then(|stats| stats.get::<u64>("rendered").ok())
        .unwrap_or(0)
}

fn read_i32_property(element: &gst::Element, name: &str) -> Option<i32> {
    let value = element.property_value(name);
    value.get::<i32>().ok().or_else(|| {
        value
            .get::<i64>()
            .ok()
            .and_then(|value| i32::try_from(value).ok())
    })
}

fn read_queue_max(pipeline: &gst::Pipeline) -> u64 {
    let mut max = 0u64;
    for element in pipeline.iterate_elements() {
        let Ok(element) = element else {
            continue;
        };
        let is_queue = element
            .factory()
            .is_some_and(|factory| factory.name().as_str() == "queue");
        if !is_queue {
            continue;
        }
        if let Some(level) = read_u64_property(&element, "current-level-buffers") {
            max = max.max(level);
        }
    }
    max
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

impl StopReason {
    fn describe(&self) -> String {
        match self {
            StopReason::Eos => "Eos".to_string(),
            StopReason::Stalled => "Stalled".to_string(),
            StopReason::Error(error) => error.clone(),
            StopReason::Shutdown => "Shutdown".to_string(),
        }
    }
}
