use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::events::{CameraState, DaemonEvent, EventCounterHandle, EventPublisher};
use crate::stats::CameraStats;

const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
const MAX_REQUEST_BYTES: usize = 8192;
const MAX_CONNECTIONS: usize = 64;
const WORKER_IO_TIMEOUT: Duration = Duration::from_millis(100);
const REQUEST_DEADLINE: Duration = Duration::from_secs(2);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const API_ROUTE_COUNT: usize = 6;
const API_STATUS_COUNT: usize = 9;
const API_METRIC_SLOTS: usize = API_ROUTE_COUNT * API_STATUS_COUNT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiRoute {
    Health,
    Frames,
    FrameDetail,
    FrameImage,
    FrameRaw,
    Unknown,
}

impl ApiRoute {
    pub const ALL: [ApiRoute; API_ROUTE_COUNT] = [
        ApiRoute::Health,
        ApiRoute::Frames,
        ApiRoute::FrameDetail,
        ApiRoute::FrameImage,
        ApiRoute::FrameRaw,
        ApiRoute::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ApiRoute::Health => "health",
            ApiRoute::Frames => "frames",
            ApiRoute::FrameDetail => "frame_detail",
            ApiRoute::FrameImage => "frame_image",
            ApiRoute::FrameRaw => "frame_raw",
            ApiRoute::Unknown => "unknown",
        }
    }

    fn index(self) -> usize {
        match self {
            ApiRoute::Health => 0,
            ApiRoute::Frames => 1,
            ApiRoute::FrameDetail => 2,
            ApiRoute::FrameImage => 3,
            ApiRoute::FrameRaw => 4,
            ApiRoute::Unknown => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiStatus {
    Ok,
    PartialContent,
    BadRequest,
    NotFound,
    MethodNotAllowed,
    RequestTimeout,
    RangeNotSatisfiable,
    RequestTooLarge,
    InternalError,
}

impl ApiStatus {
    pub const ALL: [ApiStatus; API_STATUS_COUNT] = [
        ApiStatus::Ok,
        ApiStatus::PartialContent,
        ApiStatus::BadRequest,
        ApiStatus::NotFound,
        ApiStatus::MethodNotAllowed,
        ApiStatus::RequestTimeout,
        ApiStatus::RangeNotSatisfiable,
        ApiStatus::RequestTooLarge,
        ApiStatus::InternalError,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ApiStatus::Ok => "200",
            ApiStatus::PartialContent => "206",
            ApiStatus::BadRequest => "400",
            ApiStatus::NotFound => "404",
            ApiStatus::MethodNotAllowed => "405",
            ApiStatus::RequestTimeout => "408",
            ApiStatus::RangeNotSatisfiable => "416",
            ApiStatus::RequestTooLarge => "431",
            ApiStatus::InternalError => "500",
        }
    }

    pub fn from_http_status(status: &str) -> Self {
        match status.split_whitespace().next() {
            Some("200") => ApiStatus::Ok,
            Some("206") => ApiStatus::PartialContent,
            Some("400") => ApiStatus::BadRequest,
            Some("404") => ApiStatus::NotFound,
            Some("405") => ApiStatus::MethodNotAllowed,
            Some("408") => ApiStatus::RequestTimeout,
            Some("416") => ApiStatus::RangeNotSatisfiable,
            Some("431") => ApiStatus::RequestTooLarge,
            _ => ApiStatus::InternalError,
        }
    }

    fn index(self) -> usize {
        match self {
            ApiStatus::Ok => 0,
            ApiStatus::PartialContent => 1,
            ApiStatus::BadRequest => 2,
            ApiStatus::NotFound => 3,
            ApiStatus::MethodNotAllowed => 4,
            ApiStatus::RequestTimeout => 5,
            ApiStatus::RangeNotSatisfiable => 6,
            ApiStatus::RequestTooLarge => 7,
            ApiStatus::InternalError => 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRequestMetric {
    pub route: &'static str,
    pub status: &'static str,
    pub value: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApiMetricsSnapshot {
    pub requests: Vec<ApiRequestMetric>,
    pub active_connections: u64,
    pub connection_limit_rejections_total: u64,
    pub connection_spawn_rejections_total: u64,
    pub query_errors_total: u64,
    pub internal_errors_total: u64,
    pub query_duration_sum_nanos: u64,
    pub query_duration_count: u64,
}

struct ApiMetricsInner {
    requests: [AtomicU64; API_METRIC_SLOTS],
    active_connections: AtomicUsize,
    connection_limit_rejections: AtomicU64,
    connection_spawn_rejections: AtomicU64,
    query_errors: AtomicU64,
    internal_errors: AtomicU64,
    query_duration_sum_nanos: AtomicU64,
    query_duration_count: AtomicU64,
}

#[derive(Clone)]
pub struct ApiMetrics {
    inner: Arc<ApiMetricsInner>,
}

impl ApiMetrics {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ApiMetricsInner {
                requests: std::array::from_fn(|_| AtomicU64::new(0)),
                active_connections: AtomicUsize::new(0),
                connection_limit_rejections: AtomicU64::new(0),
                connection_spawn_rejections: AtomicU64::new(0),
                query_errors: AtomicU64::new(0),
                internal_errors: AtomicU64::new(0),
                query_duration_sum_nanos: AtomicU64::new(0),
                query_duration_count: AtomicU64::new(0),
            }),
        }
    }

    pub fn record_request(
        &self,
        route: ApiRoute,
        status: ApiStatus,
        error_code: Option<&str>,
        duration: Duration,
    ) {
        let slot = route.index() * API_STATUS_COUNT + status.index();
        self.inner.requests[slot].fetch_add(1, Ordering::Relaxed);
        match error_code {
            Some("invalid_query" | "invalid_id" | "invalid_range") => {
                self.inner.query_errors.fetch_add(1, Ordering::Relaxed);
            }
            Some("internal_error") => {
                self.inner.internal_errors.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let _ = self.inner.query_duration_sum_nanos.try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |current| Some(current.saturating_add(nanos)),
        );
        self.inner
            .query_duration_count
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn try_begin_connection(&self, max_connections: usize) -> bool {
        let mut current = self.inner.active_connections.load(Ordering::Relaxed);
        loop {
            if current >= max_connections {
                return false;
            }
            match self.inner.active_connections.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn end_connection(&self) {
        let _ = self.inner.active_connections.try_update(
            Ordering::AcqRel,
            Ordering::Relaxed,
            |current| Some(current.saturating_sub(1)),
        );
    }

    pub fn record_connection_limit_rejection(&self) {
        self.inner
            .connection_limit_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_connection_spawn_rejection(&self) {
        self.inner
            .connection_spawn_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> ApiMetricsSnapshot {
        let mut requests = Vec::with_capacity(API_METRIC_SLOTS);
        for route in ApiRoute::ALL {
            for status in ApiStatus::ALL {
                let slot = route.index() * API_STATUS_COUNT + status.index();
                requests.push(ApiRequestMetric {
                    route: route.as_str(),
                    status: status.as_str(),
                    value: self.inner.requests[slot].load(Ordering::Relaxed),
                });
            }
        }
        ApiMetricsSnapshot {
            requests,
            active_connections: self.inner.active_connections.load(Ordering::Relaxed) as u64,
            connection_limit_rejections_total: self
                .inner
                .connection_limit_rejections
                .load(Ordering::Relaxed),
            connection_spawn_rejections_total: self
                .inner
                .connection_spawn_rejections
                .load(Ordering::Relaxed),
            query_errors_total: self.inner.query_errors.load(Ordering::Relaxed),
            internal_errors_total: self.inner.internal_errors.load(Ordering::Relaxed),
            query_duration_sum_nanos: self.inner.query_duration_sum_nanos.load(Ordering::Relaxed),
            query_duration_count: self.inner.query_duration_count.load(Ordering::Relaxed),
        }
    }
}

impl Default for ApiMetrics {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CameraMetrics {
    pub stats: CameraStats,
    pub state: CameraState,
    pub restarts_total: u64,
    pub errors_total: u64,
    pub last_error: Option<String>,
}

impl Default for CameraMetrics {
    fn default() -> Self {
        Self {
            stats: CameraStats::default(),
            state: CameraState::Stopped,
            restarts_total: 0,
            errors_total: 0,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetricsSnapshot {
    pub version: &'static str,
    pub process_start_time_seconds: u64,
    pub uptime_seconds: u64,
    pub resident_memory_bytes: Option<u64>,
    pub process_errors_total: u64,
    pub event_queue_capacity: usize,
    pub events_published_total: u64,
    pub events_dropped_total: u64,
    pub events_dropped_full_total: u64,
    pub events_dropped_disconnected_total: u64,
    pub metrics_requests_total: u64,
    pub api: ApiMetricsSnapshot,
    pub cameras: BTreeMap<String, CameraMetrics>,
}

struct MetricsData {
    started: SystemTime,
    started_unix_seconds: u64,
    process_errors_total: u64,
    cameras: BTreeMap<String, CameraMetrics>,
}

struct StoreInner {
    data: RwLock<MetricsData>,
    counters: EventCounterHandle,
    capacity: usize,
    metrics_requests_total: AtomicU64,
    api: ApiMetrics,
}

#[derive(Clone)]
pub struct MetricsStore {
    inner: Arc<StoreInner>,
}

impl MetricsStore {
    pub fn new<I, S>(
        camera_ids: I,
        counters: EventCounterHandle,
        capacity: usize,
        started: SystemTime,
    ) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut cameras = BTreeMap::new();
        for camera_id in camera_ids {
            cameras.insert(camera_id.into(), CameraMetrics::default());
        }
        let started_unix_seconds = started
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self {
            inner: Arc::new(StoreInner {
                data: RwLock::new(MetricsData {
                    started,
                    started_unix_seconds,
                    process_errors_total: 0,
                    cameras,
                }),
                counters,
                capacity,
                metrics_requests_total: AtomicU64::new(0),
                api: ApiMetrics::new(),
            }),
        }
    }

    pub fn api_metrics(&self) -> ApiMetrics {
        self.inner.api.clone()
    }

    pub fn from_publisher<I, S>(camera_ids: I, publisher: &EventPublisher) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new(
            camera_ids,
            publisher.counter_handle(),
            publisher.capacity(),
            SystemTime::now(),
        )
    }

    pub fn apply(&self, event: DaemonEvent) {
        let mut data = self
            .inner
            .data
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match event {
            DaemonEvent::CameraState {
                camera_id, state, ..
            } => {
                let camera = data.cameras.entry(camera_id).or_default();
                if state == CameraState::Restarting {
                    camera.restarts_total = camera.restarts_total.saturating_add(1);
                }
                camera.state = state;
            }
            DaemonEvent::Error {
                camera_id: Some(camera_id),
                message,
            } => {
                let camera = data.cameras.entry(camera_id).or_default();
                camera.errors_total = camera.errors_total.saturating_add(1);
                camera.last_error = Some(message);
            }
            DaemonEvent::Error {
                camera_id: None, ..
            } => {
                data.process_errors_total = data.process_errors_total.saturating_add(1);
            }
            DaemonEvent::FrameSaved { camera_id, .. } => {
                let camera = data.cameras.entry(camera_id).or_default();
                camera.stats.saved = camera.stats.saved.saturating_add(1);
            }
            DaemonEvent::FramePruned { .. } => {}
            DaemonEvent::FrameRejected { camera_id, .. } => {
                let camera = data.cameras.entry(camera_id).or_default();
                camera.stats.rejected = camera.stats.rejected.saturating_add(1);
            }
            DaemonEvent::DetectionUpdate {
                camera_id,
                detections,
            } => {
                let camera = data.cameras.entry(camera_id).or_default();
                camera.stats.detections = Some(detections);
            }
            DaemonEvent::StatsUpdate { camera_id, stats }
            | DaemonEvent::StatsSummary {
                camera_id, stats, ..
            } => {
                let camera = data.cameras.entry(camera_id).or_default();
                camera.stats = stats;
            }
            DaemonEvent::TrackLifecycle { .. } => {}
        }
    }

    pub fn record_metrics_request(&self) {
        self.inner
            .metrics_requests_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let data = self
            .inner
            .data
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = SystemTime::now();
        let uptime_seconds = now
            .duration_since(data.started)
            .unwrap_or_default()
            .as_secs();
        let counters = self.inner.counters.snapshot();
        MetricsSnapshot {
            version: env!("CARGO_PKG_VERSION"),
            process_start_time_seconds: data.started_unix_seconds,
            uptime_seconds,
            resident_memory_bytes: resident_memory_bytes(),
            process_errors_total: data.process_errors_total,
            event_queue_capacity: self.inner.capacity,
            events_published_total: counters.published,
            events_dropped_total: counters.dropped_total,
            events_dropped_full_total: counters.dropped_full,
            events_dropped_disconnected_total: counters.dropped_disconnected,
            metrics_requests_total: self.inner.metrics_requests_total.load(Ordering::Relaxed),
            api: self.inner.api.snapshot(),
            cameras: data.cameras.clone(),
        }
    }

    pub fn render(&self) -> String {
        format_prometheus(&self.snapshot())
    }
}

fn resident_memory_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let kilobytes: u64 = parts.next()?.parse().ok()?;
        match parts.next().unwrap_or("kB") {
            unit if unit.eq_ignore_ascii_case("kb") => return kilobytes.checked_mul(1024),
            _ => return None,
        }
    }
    None
}

fn escape_label_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn write_metric_header(out: &mut String, name: &str, help: &str, metric_type: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {metric_type}");
}

fn write_process_metric(out: &mut String, name: &str, help: &str, metric_type: &str, value: u64) {
    write_metric_header(out, name, help, metric_type);
    let _ = writeln!(out, "{name} {value}");
}

fn write_camera_metric<F>(
    out: &mut String,
    name: &str,
    help: &str,
    metric_type: &str,
    cameras: &BTreeMap<String, CameraMetrics>,
    mut value: F,
) where
    F: FnMut(&CameraMetrics) -> Option<String>,
{
    let mut lines = Vec::new();
    for (camera_id, camera) in cameras {
        if let Some(value) = value(camera) {
            lines.push(format!(
                "{name}{{camera=\"{}\"}} {value}",
                escape_label_value(camera_id)
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    write_metric_header(out, name, help, metric_type);
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
}

pub fn format_prometheus(snapshot: &MetricsSnapshot) -> String {
    let mut out = String::new();
    write_metric_header(
        &mut out,
        "pharus_build_info",
        "Build information for the Pharus process.",
        "gauge",
    );
    let _ = writeln!(
        out,
        "pharus_build_info{{version=\"{}\"}} 1",
        escape_label_value(snapshot.version)
    );
    write_process_metric(
        &mut out,
        "pharus_process_start_time_seconds",
        "Unix time when the Pharus process started.",
        "gauge",
        snapshot.process_start_time_seconds,
    );
    write_process_metric(
        &mut out,
        "pharus_process_uptime_seconds",
        "Seconds since the Pharus process started.",
        "gauge",
        snapshot.uptime_seconds,
    );
    if let Some(memory) = snapshot.resident_memory_bytes {
        write_process_metric(
            &mut out,
            "pharus_process_resident_memory_bytes",
            "Resident set size of the Pharus process in bytes.",
            "gauge",
            memory,
        );
    }
    write_process_metric(
        &mut out,
        "pharus_process_errors_total",
        "Process-level daemon errors not tied to a camera.",
        "counter",
        snapshot.process_errors_total,
    );
    write_process_metric(
        &mut out,
        "pharus_event_queue_capacity",
        "Configured capacity of the bounded daemon event channel.",
        "gauge",
        snapshot.event_queue_capacity as u64,
    );
    write_process_metric(
        &mut out,
        "pharus_events_published_total",
        "Daemon events accepted by the bounded event channel.",
        "counter",
        snapshot.events_published_total,
    );
    write_process_metric(
        &mut out,
        "pharus_events_dropped_total",
        "Daemon events dropped because the event channel was full or disconnected.",
        "counter",
        snapshot.events_dropped_total,
    );
    write_process_metric(
        &mut out,
        "pharus_events_dropped_full_total",
        "Daemon events dropped because the bounded event channel was full.",
        "counter",
        snapshot.events_dropped_full_total,
    );
    write_process_metric(
        &mut out,
        "pharus_events_dropped_disconnected_total",
        "Daemon events dropped because the event consumer was disconnected.",
        "counter",
        snapshot.events_dropped_disconnected_total,
    );
    write_process_metric(
        &mut out,
        "pharus_metrics_requests_total",
        "Successful GET /metrics requests served.",
        "counter",
        snapshot.metrics_requests_total,
    );

    let cameras = &snapshot.cameras;
    write_camera_metric(
        &mut out,
        "pharus_camera_up",
        "Whether the camera supervisor currently has a streaming pipeline (1) or not (0).",
        "gauge",
        cameras,
        |camera| {
            Some(
                if camera.state == CameraState::Streaming {
                    "1"
                } else {
                    "0"
                }
                .to_string(),
            )
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_restarts_total",
        "Camera pipeline restarts observed by the supervisor.",
        "counter",
        cameras,
        |camera| Some(camera.restarts_total.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_errors_total",
        "Camera errors observed by the supervisor.",
        "counter",
        cameras,
        |camera| Some(camera.errors_total.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_frames_in_total",
        "Frames entering the detection rate limiter.",
        "counter",
        cameras,
        |camera| Some(camera.stats.frames_in.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_frames_out_total",
        "Frames leaving the detection rate limiter.",
        "counter",
        cameras,
        |camera| Some(camera.stats.frames_out.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_detect_dropped_total",
        "Frames dropped by the detection rate limiter.",
        "counter",
        cameras,
        |camera| Some(camera.stats.detect_dropped.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_save_dropped_total",
        "Frames dropped by the save rate limiter or cooldown.",
        "counter",
        cameras,
        |camera| Some(camera.stats.save_dropped.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_dropped_total",
        "Frames dropped by rate limits, cooldowns, or label filtering.",
        "counter",
        cameras,
        |camera| Some(camera.stats.dropped().to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_saved_total",
        "Saved logical frames (annotated/raw pairs count once).",
        "counter",
        cameras,
        |camera| Some(camera.stats.saved.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_rejected_total",
        "Rejected frames, discarded pending pairs, and failed finalizations.",
        "counter",
        cameras,
        |camera| Some(camera.stats.rejected.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_detections_total",
        "Decoded detections from the detector appsink branch.",
        "counter",
        cameras,
        |camera| camera.stats.detections.map(|count| count.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_inference_latency_milliseconds",
        "Average tensor_filter inference latency in milliseconds.",
        "gauge",
        cameras,
        |camera| {
            camera
                .stats
                .latency_ms
                .filter(|latency| latency.is_finite())
                .map(|latency| format!("{latency:.3}"))
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_queue_max",
        "Highest sampled queue depth across the camera pipeline.",
        "gauge",
        cameras,
        |camera| Some(camera.stats.queue_max.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_pruned_total",
        "Frames removed by per-camera file caps or age retention.",
        "counter",
        cameras,
        |camera| Some(camera.stats.pruned.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_motion_evaluated_total",
        "Frames inspected by the optional motion gate.",
        "counter",
        cameras,
        |camera| {
            camera
                .stats
                .motion
                .map(|motion| motion.evaluated.to_string())
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_motion_triggered_total",
        "Frames forwarded to the detector by the optional motion gate.",
        "counter",
        cameras,
        |camera| {
            camera
                .stats
                .motion
                .map(|motion| motion.triggered.to_string())
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_motion_skipped_total",
        "Frames dropped by the optional motion gate.",
        "counter",
        cameras,
        |camera| camera.stats.motion.map(|motion| motion.skipped.to_string()),
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_tracks_active",
        "Object tracks currently active for the camera.",
        "gauge",
        cameras,
        |camera| {
            camera
                .stats
                .tracking
                .map(|tracking| tracking.active.to_string())
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_tracks_started_total",
        "Object tracks created by the camera tracker.",
        "counter",
        cameras,
        |camera| {
            camera
                .stats
                .tracking
                .map(|tracking| tracking.started.to_string())
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_tracks_ended_total",
        "Object tracks ended by the camera tracker.",
        "counter",
        cameras,
        |camera| {
            camera
                .stats
                .tracking
                .map(|tracking| tracking.ended.to_string())
        },
    );
    write_camera_metric(
        &mut out,
        "pharus_camera_tracks_dropped_total",
        "Unmatched detections that could not start a track at the track capacity bound.",
        "counter",
        cameras,
        |camera| {
            camera
                .stats
                .tracking
                .map(|tracking| tracking.dropped.to_string())
        },
    );

    let api = &snapshot.api;
    write_metric_header(
        &mut out,
        "pharus_api_requests_total",
        "Completed API HTTP requests by fixed route and status code.",
        "counter",
    );
    for metric in &api.requests {
        let _ = writeln!(
            out,
            "pharus_api_requests_total{{route=\"{}\",status=\"{}\"}} {}",
            escape_label_value(metric.route),
            escape_label_value(metric.status),
            metric.value
        );
    }
    write_process_metric(
        &mut out,
        "pharus_api_active_connections",
        "API connections currently being handled by a worker.",
        "gauge",
        api.active_connections,
    );
    write_metric_header(
        &mut out,
        "pharus_api_connection_rejections_total",
        "Accepted API connections rejected before request handling.",
        "counter",
    );
    let _ = writeln!(
        out,
        "pharus_api_connection_rejections_total{{reason=\"connection_limit\"}} {}",
        api.connection_limit_rejections_total
    );
    let _ = writeln!(
        out,
        "pharus_api_connection_rejections_total{{reason=\"spawn\"}} {}",
        api.connection_spawn_rejections_total
    );
    write_process_metric(
        &mut out,
        "pharus_api_query_errors_total",
        "API requests rejected with invalid query or id errors.",
        "counter",
        api.query_errors_total,
    );
    write_process_metric(
        &mut out,
        "pharus_api_internal_errors_total",
        "API requests that failed with internal errors.",
        "counter",
        api.internal_errors_total,
    );
    write_metric_header(
        &mut out,
        "pharus_api_query_duration_seconds",
        "Total and count of API request handling durations in seconds.",
        "summary",
    );
    let duration_seconds = api.query_duration_sum_nanos as f64 / 1_000_000_000.0;
    let _ = writeln!(
        out,
        "pharus_api_query_duration_seconds_sum {duration_seconds:.9}"
    );
    let _ = writeln!(
        out,
        "pharus_api_query_duration_seconds_count {}",
        api.query_duration_count
    );
    out
}

pub struct MetricsServer {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MetricsServer {
    pub fn start(store: MetricsStore, bind: SocketAddr) -> Result<Self> {
        let listener = TcpListener::bind(bind)
            .with_context(|| format!("cannot bind metrics listener on {bind}"))?;
        listener
            .set_nonblocking(true)
            .with_context(|| format!("cannot configure metrics listener on {bind}"))?;
        let local_addr = listener
            .local_addr()
            .with_context(|| format!("cannot inspect metrics listener on {bind}"))?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let active = Arc::new(AtomicUsize::new(0));
        let handle = thread::Builder::new()
            .name("pharus-metrics".to_string())
            .spawn(move || serve_metrics(listener, store, thread_shutdown, active))
            .context("cannot spawn the metrics listener thread")?;
        Ok(Self {
            local_addr,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stop(mut self) {
        self.stop_internal();
    }

    fn stop_internal(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MetricsServer {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn serve_metrics(
    listener: TcpListener,
    store: MetricsStore,
    shutdown: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !shutdown.load(Ordering::Relaxed) {
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                let handle = workers.remove(index);
                let _ = handle.join();
            } else {
                index += 1;
            }
        }

        match listener.accept() {
            Ok((stream, _peer)) => {
                if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    drop(stream);
                    continue;
                }
                active.fetch_add(1, Ordering::Relaxed);
                let store = store.clone();
                let shutdown = Arc::clone(&shutdown);
                let active_for_worker = Arc::clone(&active);
                match thread::Builder::new()
                    .name("pharus-metrics-conn".to_string())
                    .spawn(move || {
                        let _guard = ActiveGuard(active_for_worker);
                        handle_connection(stream, &store, &shutdown);
                    }) {
                    Ok(handle) => workers.push(handle),
                    Err(_error) => {
                        active.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                eprintln!("pharus: metrics accept failed: {error}");
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
        }
    }
    for handle in workers {
        let _ = handle.join();
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
        return Some(position);
    }
    buffer.windows(2).position(|window| window == b"\n\n")
}

fn handle_connection(mut stream: TcpStream, store: &MetricsStore, shutdown: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(WORKER_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WORKER_IO_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_REQUEST_BYTES {
                    let _ = send_response(
                        &mut stream,
                        "431 Request Header Fields Too Large",
                        "",
                        b"request headers too large\n",
                        shutdown,
                    );
                    return;
                }
                if let Some(position) = find_header_end(&buffer) {
                    break Some(position);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return,
        }
    };
    let Some(header_end) = header_end else {
        let _ = send_response(
            &mut stream,
            "400 Bad Request",
            "",
            b"incomplete request\n",
            shutdown,
        );
        return;
    };
    let Ok(request) = std::str::from_utf8(&buffer[..header_end]) else {
        let _ = send_response(
            &mut stream,
            "400 Bad Request",
            "",
            b"malformed request\n",
            shutdown,
        );
        return;
    };
    let request_line = request.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next();
    let target = parts.next();
    let version = parts.next();
    if method.is_none()
        || target.is_none()
        || version.is_none()
        || parts.next().is_some()
        || !version.is_some_and(|version| version.starts_with("HTTP/"))
    {
        let _ = send_response(
            &mut stream,
            "400 Bad Request",
            "",
            b"malformed request line\n",
            shutdown,
        );
        return;
    }
    let method = method.unwrap_or_default();
    let target = target.unwrap_or_default();
    if method != "GET" {
        let _ = send_response(
            &mut stream,
            "405 Method Not Allowed",
            "Allow: GET\r\n",
            b"method not allowed\n",
            shutdown,
        );
        return;
    }
    if target != "/metrics" {
        let _ = send_response(&mut stream, "404 Not Found", "", b"not found\n", shutdown);
        return;
    }
    store.record_metrics_request();
    let body = store.render();
    let _ = send_response(&mut stream, "200 OK", "", body.as_bytes(), shutdown);
}

fn send_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &str,
    body: &[u8],
    shutdown: &AtomicBool,
) -> io::Result<()> {
    let headers = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {METRICS_CONTENT_TYPE}\r\n\
         Content-Length: {}\r\n\
         {extra_headers}\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let mut response = headers.into_bytes();
    response.extend_from_slice(body);
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut written = 0usize;
    while written < response.len() {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "metrics response interrupted",
            ));
        }
        match stream.write(&response[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "metrics client stopped accepting bytes",
                ))
            }
            Ok(count) => written += count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    let _ = stream.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{event_channel, CameraState, DaemonEvent};
    use crate::stats::CameraStats;
    use std::net::TcpStream;

    fn empty_snapshot() -> MetricsSnapshot {
        MetricsSnapshot {
            version: "test",
            process_start_time_seconds: 100,
            uptime_seconds: 5,
            resident_memory_bytes: None,
            process_errors_total: 0,
            event_queue_capacity: 16,
            events_published_total: 0,
            events_dropped_total: 0,
            events_dropped_full_total: 0,
            events_dropped_disconnected_total: 0,
            metrics_requests_total: 0,
            api: ApiMetricsSnapshot::default(),
            cameras: BTreeMap::new(),
        }
    }

    fn camera_metrics(stats: CameraStats, state: CameraState) -> CameraMetrics {
        CameraMetrics {
            stats,
            state,
            restarts_total: 0,
            errors_total: 0,
            last_error: None,
        }
    }

    #[test]
    fn prometheus_output_contains_headers_and_camera_counters() {
        let stats = CameraStats {
            frames_in: 120,
            frames_out: 10,
            detect_dropped: 108,
            save_dropped: 2,
            saved: 8,
            rejected: 1,
            detections: Some(15),
            latency_ms: Some(18.4),
            queue_max: 3,
            pruned: 4,
            motion: Some(crate::stats::MotionTotals {
                evaluated: 30,
                triggered: 4,
                skipped: 26,
            }),
            tracking: Some(crate::tracking::TrackingTotals {
                active: 2,
                started: 5,
                ended: 3,
                dropped: 1,
            }),
        };
        let mut snapshot = empty_snapshot();
        snapshot.events_published_total = 42;
        snapshot.events_dropped_total = 2;
        snapshot.events_dropped_full_total = 2;
        snapshot.cameras.insert(
            "cam0".to_string(),
            CameraMetrics {
                stats,
                state: CameraState::Streaming,
                restarts_total: 2,
                errors_total: 1,
                last_error: Some("oops".to_string()),
            },
        );
        let text = format_prometheus(&snapshot);
        assert!(text.contains("# TYPE pharus_camera_saved_total counter"));
        assert!(text.contains("pharus_camera_up{camera=\"cam0\"} 1"));
        assert!(text.contains("pharus_camera_restarts_total{camera=\"cam0\"} 2"));
        assert!(text.contains("pharus_camera_errors_total{camera=\"cam0\"} 1"));
        assert!(text.contains("pharus_camera_frames_in_total{camera=\"cam0\"} 120"));
        assert!(text.contains("pharus_camera_frames_out_total{camera=\"cam0\"} 10"));
        assert!(text.contains("pharus_camera_detect_dropped_total{camera=\"cam0\"} 108"));
        assert!(text.contains("pharus_camera_save_dropped_total{camera=\"cam0\"} 2"));
        assert!(text.contains("pharus_camera_dropped_total{camera=\"cam0\"} 111"));
        assert!(text.contains("pharus_camera_saved_total{camera=\"cam0\"} 8"));
        assert!(text.contains("pharus_camera_rejected_total{camera=\"cam0\"} 1"));
        assert!(text.contains("pharus_camera_detections_total{camera=\"cam0\"} 15"));
        assert!(
            text.contains("pharus_camera_inference_latency_milliseconds{camera=\"cam0\"} 18.400")
        );
        assert!(text.contains("pharus_camera_queue_max{camera=\"cam0\"} 3"));
        assert!(text.contains("pharus_camera_pruned_total{camera=\"cam0\"} 4"));
        assert!(text.contains("pharus_camera_motion_evaluated_total{camera=\"cam0\"} 30"));
        assert!(text.contains("pharus_camera_motion_triggered_total{camera=\"cam0\"} 4"));
        assert!(text.contains("pharus_camera_motion_skipped_total{camera=\"cam0\"} 26"));
        assert!(text.contains("pharus_camera_tracks_active{camera=\"cam0\"} 2"));
        assert!(text.contains("pharus_camera_tracks_started_total{camera=\"cam0\"} 5"));
        assert!(text.contains("pharus_camera_tracks_ended_total{camera=\"cam0\"} 3"));
        assert!(text.contains("pharus_camera_tracks_dropped_total{camera=\"cam0\"} 1"));
        assert!(text.contains("pharus_events_published_total 42"));
        assert!(text.contains("pharus_events_dropped_total 2"));
        assert!(text.contains("pharus_event_queue_capacity 16"));
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn prometheus_output_escapes_camera_labels_and_omits_unknown_optional_values() {
        let mut snapshot = empty_snapshot();
        snapshot.cameras.insert(
            "cam\"0\\x\n".to_string(),
            camera_metrics(CameraStats::default(), CameraState::Stopped),
        );
        let text = format_prometheus(&snapshot);
        assert!(text.contains("pharus_camera_saved_total{camera=\"cam\\\"0\\\\x\\n\"} 0"));
        assert!(text.contains("pharus_camera_up{camera=\"cam\\\"0\\\\x\\n\"} 0"));
        assert!(!text.contains("pharus_camera_detections_total"));
        assert!(!text.contains("pharus_camera_inference_latency_milliseconds"));
        assert!(!text.contains("pharus_camera_motion_evaluated_total"));
        assert!(!text.contains("pharus_camera_tracks_active"));
        assert!(!text.contains("pharus_camera_tracks_started_total"));
        assert!(!text.contains("pharus_process_resident_memory_bytes"));
    }

    #[test]
    fn store_applies_events_accumulates_restarts_and_preserves_cumulative_counters() {
        let (publisher, _receiver) = event_channel(4);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        assert_eq!(store.snapshot().cameras["cam0"].state, CameraState::Stopped);
        store.apply(DaemonEvent::CameraState {
            camera_id: "cam0".to_string(),
            state: CameraState::Starting,
            reason: None,
        });
        store.apply(DaemonEvent::CameraState {
            camera_id: "cam0".to_string(),
            state: CameraState::Streaming,
            reason: None,
        });
        store.apply(DaemonEvent::FrameSaved {
            camera_id: "cam0".to_string(),
            filename: "frame00000001.jpg".to_string(),
            raw_filename: None,
            timestamp_unix_ns: 1_700_000_000_000_000_000,
            width: 640,
            height: 360,
            detections: Vec::new(),
        });
        store.apply(DaemonEvent::FrameRejected {
            camera_id: "cam0".to_string(),
            reason: crate::events::FrameRejectReason::LabelFilter,
        });
        store.apply(DaemonEvent::DetectionUpdate {
            camera_id: "cam0".to_string(),
            detections: 5,
        });
        let snapshot = store.snapshot();
        let camera = &snapshot.cameras["cam0"];
        assert_eq!(camera.state, CameraState::Streaming);
        assert_eq!(camera.stats.saved, 1);
        assert_eq!(camera.stats.rejected, 1);
        assert_eq!(camera.stats.detections, Some(5));

        let cumulative = CameraStats {
            frames_in: 10,
            saved: 1,
            rejected: 1,
            detections: Some(5),
            ..CameraStats::default()
        };
        store.apply(DaemonEvent::TrackLifecycle {
            camera_id: "cam0".to_string(),
            event: crate::tracking::TrackEvent {
                track_id: 1,
                kind: crate::tracking::TrackEventKind::Updated,
                state: crate::tracking::TrackState::Confirmed,
                pts_ns: 100,
                label: "person".to_string(),
                class_id: 0,
                hits: 2,
                missed: 0,
                detection: None,
                best_detection: crate::metadata::Detection {
                    label: "person".to_string(),
                    class_id: 0,
                    score: 0.9,
                    box_: crate::metadata::BoxMetadata {
                        x: 0,
                        y: 0,
                        width: 10,
                        height: 10,
                    },
                    normalized_box: crate::metadata::NormalizedBox {
                        xmin: 0.0,
                        ymin: 0.0,
                        xmax: 0.1,
                        ymax: 0.1,
                    },
                },
                best_pts_ns: 100,
                reason: None,
            },
        });
        store.apply(DaemonEvent::StatsUpdate {
            camera_id: "cam0".to_string(),
            stats: cumulative.clone(),
        });
        store.apply(DaemonEvent::CameraState {
            camera_id: "cam0".to_string(),
            state: CameraState::Restarting,
            reason: Some("stalled".to_string()),
        });
        store.apply(DaemonEvent::Error {
            camera_id: Some("cam0".to_string()),
            message: "boom".to_string(),
        });
        let after_restart = store.snapshot();
        let camera = &after_restart.cameras["cam0"];
        assert_eq!(camera.state, CameraState::Restarting);
        assert_eq!(camera.restarts_total, 1);
        assert_eq!(camera.errors_total, 1);
        assert_eq!(camera.last_error.as_deref(), Some("boom"));
        assert_eq!(camera.stats, cumulative);

        let updated = CameraStats {
            frames_in: 25,
            saved: 4,
            detections: Some(9),
            ..CameraStats::default()
        };
        store.apply(DaemonEvent::StatsSummary {
            camera_id: "cam0".to_string(),
            stats: updated.clone(),
            final_update: true,
        });
        assert_eq!(store.snapshot().cameras["cam0"].stats, updated);
        store.apply(DaemonEvent::Error {
            camera_id: None,
            message: "display".to_string(),
        });
        assert_eq!(store.snapshot().process_errors_total, 1);
        assert_eq!(store.snapshot().metrics_requests_total, 0);
    }

    #[test]
    fn rendered_metrics_track_event_drops_and_requests() {
        let (publisher, receiver) = event_channel(1);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        publisher
            .try_send(DaemonEvent::DetectionUpdate {
                camera_id: "cam0".to_string(),
                detections: 1,
            })
            .unwrap();
        assert_eq!(
            publisher.try_send(DaemonEvent::DetectionUpdate {
                camera_id: "cam0".to_string(),
                detections: 2,
            }),
            Err(crate::events::EventSendError::Full)
        );
        drop(receiver);
        store.record_metrics_request();
        let text = store.render();
        assert!(text.contains("pharus_events_published_total 1"));
        assert!(text.contains("pharus_events_dropped_total 1"));
        assert!(text.contains("pharus_events_dropped_full_total 1"));
        assert!(text.contains("pharus_metrics_requests_total 1"));
        assert!(!text.contains("pharus_camera_detections_total"));
    }

    fn send_request(address: SocketAddr, request: &[u8]) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(request).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn endpoint_serves_metrics_and_handles_unknown_routes_and_methods() {
        let (publisher, _receiver) = event_channel(8);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        let server = MetricsServer::start(store, "127.0.0.1:0".parse().unwrap()).unwrap();
        let address = server.local_addr();

        let response = send_request(address, b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.contains("Content-Type: text/plain; version=0.0.4; charset=utf-8"));
        assert!(response.contains("pharus_camera_up{camera=\"cam0\"} 0"));
        assert!(response.contains("pharus_metrics_requests_total 1"));
        assert!(response.contains("pharus_api_requests_total{route=\"health\",status=\"200\"} 0"));
        assert!(response.contains("pharus_api_active_connections 0"));

        let not_found = send_request(address, b"GET /nope HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(
            not_found.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{not_found}"
        );

        let method = send_request(
            address,
            b"POST /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(
            method.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "{method}"
        );
        assert!(method.contains("Allow: GET\r\n"));

        let malformed = send_request(address, b"this is not http\r\n\r\n");
        assert!(
            malformed.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{malformed}"
        );
        server.stop();
    }

    #[test]
    fn slow_clients_do_not_block_other_requests_or_shutdown() {
        let (publisher, _receiver) = event_channel(8);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        let server = MetricsServer::start(store, "127.0.0.1:0".parse().unwrap()).unwrap();
        let address = server.local_addr();

        let mut slow = TcpStream::connect(address).unwrap();
        slow.write_all(b"GET /metrics HTTP/1.1\r\nHost: ").unwrap();

        let started = Instant::now();
        let response = send_request(address, b"GET /metrics HTTP/1.1\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a slow client delayed another request"
        );

        let started = Instant::now();
        server.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "metrics shutdown blocked on a slow client"
        );
        drop(slow);
    }

    #[test]
    fn bind_failure_returns_a_clear_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (publisher, _receiver) = event_channel(4);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        let error = match MetricsServer::start(store, address) {
            Ok(_) => panic!("metrics listener bound an already occupied address"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(
            message.contains("cannot bind metrics listener"),
            "{message}"
        );
        assert!(message.contains(&address.to_string()), "{message}");
    }

    #[test]
    fn api_metrics_render_fixed_labels_counters_summary_and_keep_b4_series() {
        let mut baseline = empty_snapshot();
        baseline.cameras.insert(
            "cam0".to_string(),
            camera_metrics(CameraStats::default(), CameraState::Streaming),
        );
        let baseline_text = format_prometheus(&baseline);
        assert!(baseline_text.contains("pharus_camera_up{camera=\"cam0\"} 1"));
        assert!(baseline_text.contains("pharus_metrics_requests_total 0"));

        let api = ApiMetrics::new();
        api.record_request(
            ApiRoute::Health,
            ApiStatus::Ok,
            None,
            Duration::from_millis(5),
        );
        api.record_request(
            ApiRoute::Frames,
            ApiStatus::BadRequest,
            Some("invalid_query"),
            Duration::from_millis(1),
        );
        api.record_request(
            ApiRoute::FrameDetail,
            ApiStatus::BadRequest,
            Some("invalid_id"),
            Duration::from_millis(1),
        );
        api.record_request(
            ApiRoute::FrameImage,
            ApiStatus::NotFound,
            Some("not_found"),
            Duration::from_millis(2),
        );
        api.record_request(
            ApiRoute::Unknown,
            ApiStatus::InternalError,
            Some("internal_error"),
            Duration::from_millis(3),
        );
        assert!(api.try_begin_connection(1));
        assert!(!api.try_begin_connection(1));
        api.record_connection_limit_rejection();
        api.end_connection();
        api.record_connection_spawn_rejection();

        let list = api.snapshot();
        assert_eq!(list.active_connections, 0);
        assert_eq!(list.connection_limit_rejections_total, 1);
        assert_eq!(list.connection_spawn_rejections_total, 1);
        assert_eq!(list.query_errors_total, 2);
        assert_eq!(list.internal_errors_total, 1);
        assert_eq!(list.query_duration_count, 5);
        assert_eq!(list.query_duration_sum_nanos, 12_000_000);
        assert_eq!(list.requests.len(), API_ROUTE_COUNT * API_STATUS_COUNT);

        let mut snapshot = baseline;
        snapshot.api = list;
        let text = format_prometheus(&snapshot);
        for line in baseline_text.lines() {
            if !line.starts_with("pharus_api_") {
                assert!(
                    text.lines().any(|candidate| candidate == line),
                    "existing B4 line disappeared: {line}"
                );
            }
        }
        assert!(text.contains("# TYPE pharus_api_requests_total counter"));
        assert!(text.contains("pharus_api_requests_total{route=\"health\",status=\"200\"} 1"));
        assert!(text.contains("pharus_api_requests_total{route=\"frames\",status=\"400\"} 1"));
        assert!(text.contains("pharus_api_requests_total{route=\"frame_detail\",status=\"400\"} 1"));
        assert!(text.contains("pharus_api_requests_total{route=\"frame_image\",status=\"404\"} 1"));
        assert!(text.contains("pharus_api_requests_total{route=\"unknown\",status=\"500\"} 1"));
        assert!(text.contains("pharus_api_requests_total{route=\"health\",status=\"500\"} 0"));
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("pharus_api_requests_total{"))
                .count(),
            API_ROUTE_COUNT * API_STATUS_COUNT
        );
        assert!(text.contains("# TYPE pharus_api_active_connections gauge"));
        assert!(text.contains("pharus_api_active_connections 0"));
        assert!(
            text.contains("pharus_api_connection_rejections_total{reason=\"connection_limit\"} 1")
        );
        assert!(text.contains("pharus_api_connection_rejections_total{reason=\"spawn\"} 1"));
        assert!(text.contains("pharus_api_query_errors_total 2"));
        assert!(text.contains("pharus_api_internal_errors_total 1"));
        assert!(text.contains("# TYPE pharus_api_query_duration_seconds summary"));
        assert!(text.contains("pharus_api_query_duration_seconds_sum 0.012000000"));
        assert!(text.contains("pharus_api_query_duration_seconds_count 5"));
    }

    #[test]
    fn api_metrics_are_collected_without_a_metrics_server_and_shared_with_the_store() {
        let (publisher, _receiver) = event_channel(8);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        let api = store.api_metrics();
        api.record_request(
            ApiRoute::Health,
            ApiStatus::Ok,
            None,
            Duration::from_millis(2),
        );
        let snapshot = store.snapshot();
        assert_eq!(snapshot.api.query_duration_count, 1);
        assert_eq!(
            snapshot
                .api
                .requests
                .iter()
                .find(|metric| metric.route == "health" && metric.status == "200")
                .map(|metric| metric.value),
            Some(1)
        );
        let rendered = store.render();
        assert!(rendered.contains("pharus_api_requests_total{route=\"health\",status=\"200\"} 1"));
        assert!(rendered.contains("pharus_api_query_duration_seconds_count 1"));
    }
}
