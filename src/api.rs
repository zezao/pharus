use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::config::{is_safe_camera_id, ApiConfig, Config};
use crate::index::{
    CameraSummary, FrameContextQuery, FrameCursor, FrameQuery, FrameSort, FrameSummary, SqliteIndex,
};
use crate::metrics::{ApiMetrics, ApiRoute, ApiStatus};
use crate::pipeline::{parse_frame_name, parse_raw_frame_name};
use crate::ui::{find_embedded_asset, is_ui_path, EmbeddedAsset, UI_CSP};

const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";
const JPEG_CONTENT_TYPE: &str = "image/jpeg";
const MAX_REQUEST_BYTES: usize = 8192;
const WORKER_IO_TIMEOUT: Duration = Duration::from_millis(100);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const IMAGE_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_API_OFFSET: u64 = 1_000_000;
pub const MAX_API_CURSOR_BYTES: usize = 1024;
const CURSOR_VERSION: u8 = 1;
const CURSOR_PREFIX: &str = "v1.";
const SORTED_CURSOR_VERSION: u8 = 2;
const SORTED_CURSOR_PREFIX: &str = "v2.";

struct ApiState {
    database_path: PathBuf,
    output_root: Option<PathBuf>,
    serve_images: bool,
    serve_ui: bool,
    max_connections: usize,
    request_timeout: Duration,
    default_limit: usize,
    max_limit: usize,
    config: Option<Config>,
    metrics: ApiMetrics,
}

pub struct ApiServer {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    metrics: ApiMetrics,
}

impl ApiServer {
    pub fn start(index_path: &Path, output_root: &Path, config: &ApiConfig) -> Result<Self> {
        Self::start_internal(index_path, output_root, config, None, ApiMetrics::new())
    }

    pub fn start_with_metrics(
        index_path: &Path,
        output_root: &Path,
        config: &ApiConfig,
        metrics: ApiMetrics,
    ) -> Result<Self> {
        Self::start_internal(index_path, output_root, config, None, metrics)
    }

    pub fn start_with_config(
        index_path: &Path,
        output_root: &Path,
        api_config: &ApiConfig,
        config: &Config,
    ) -> Result<Self> {
        Self::start_internal(
            index_path,
            output_root,
            api_config,
            Some(config.clone()),
            ApiMetrics::new(),
        )
    }

    pub fn start_with_config_and_metrics(
        index_path: &Path,
        output_root: &Path,
        api_config: &ApiConfig,
        config: &Config,
        metrics: ApiMetrics,
    ) -> Result<Self> {
        Self::start_internal(
            index_path,
            output_root,
            api_config,
            Some(config.clone()),
            metrics,
        )
    }

    fn start_internal(
        index_path: &Path,
        output_root: &Path,
        config: &ApiConfig,
        app_config: Option<Config>,
        metrics: ApiMetrics,
    ) -> Result<Self> {
        config.validate().context("invalid API configuration")?;
        let bind = config.bind_addr()?;
        let canonical_output_root = if config.serve_images {
            Some(canonical_output_root(output_root)?)
        } else {
            None
        };
        SqliteIndex::open_read_only(index_path).with_context(|| {
            format!(
                "cannot open SQLite index read-only for the API at {}",
                index_path.display()
            )
        })?;
        let listener = TcpListener::bind(bind)
            .with_context(|| format!("cannot bind API listener on {bind}"))?;
        listener
            .set_nonblocking(true)
            .with_context(|| format!("cannot configure API listener on {bind}"))?;
        let local_addr = listener
            .local_addr()
            .with_context(|| format!("cannot inspect API listener on {bind}"))?;
        let metrics_for_server = metrics.clone();
        let state = Arc::new(ApiState {
            database_path: index_path.to_path_buf(),
            output_root: canonical_output_root,
            serve_images: config.serve_images,
            serve_ui: config.serve_ui,
            max_connections: config.max_connections,
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            default_limit: config.default_limit,
            max_limit: config.max_limit,
            config: app_config,
            metrics,
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::Builder::new()
            .name("pharus-api".to_string())
            .spawn(move || serve_api(listener, state, thread_shutdown))
            .context("cannot spawn the API listener thread")?;
        Ok(Self {
            local_addr,
            shutdown,
            handle: Some(handle),
            metrics: metrics_for_server,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn metrics(&self) -> ApiMetrics {
        self.metrics.clone()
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

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

fn canonical_output_root(output_root: &Path) -> Result<PathBuf> {
    let metadata = fs::metadata(output_root).with_context(|| {
        format!(
            "api.serve_images requires a usable output.root at {}",
            output_root.display()
        )
    })?;
    if !metadata.is_dir() {
        bail!(
            "api.serve_images requires output.root to be a directory: {}",
            output_root.display()
        );
    }
    let canonical = fs::canonicalize(output_root).with_context(|| {
        format!(
            "cannot resolve output.root for api.serve_images at {}",
            output_root.display()
        )
    })?;
    if !canonical.is_dir() {
        bail!(
            "api.serve_images requires output.root to resolve to a directory: {}",
            output_root.display()
        );
    }
    fs::read_dir(&canonical).with_context(|| {
        format!(
            "api.serve_images requires a readable output.root at {}",
            output_root.display()
        )
    })?;
    Ok(canonical)
}

struct ActiveGuard {
    metrics: ApiMetrics,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.metrics.end_connection();
    }
}

fn serve_api(listener: TcpListener, state: Arc<ApiState>, shutdown: Arc<AtomicBool>) {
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
                if !state.metrics.try_begin_connection(state.max_connections) {
                    state.metrics.record_connection_limit_rejection();
                    drop(stream);
                    continue;
                }
                let worker_state = Arc::clone(&state);
                let shutdown = Arc::clone(&shutdown);
                let metrics = state.metrics.clone();
                match thread::Builder::new()
                    .name("pharus-api-conn".to_string())
                    .spawn(move || {
                        let _guard = ActiveGuard {
                            metrics: metrics.clone(),
                        };
                        handle_connection(stream, &worker_state, &shutdown);
                    }) {
                    Ok(handle) => workers.push(handle),
                    Err(_error) => {
                        state.metrics.end_connection();
                        state.metrics.record_connection_spawn_rejection();
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                eprintln!("pharus: api accept failed: {error}");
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

struct RequestAccounting<'a> {
    metrics: &'a ApiMetrics,
    route: ApiRoute,
    started: Instant,
    recorded: bool,
}

impl<'a> RequestAccounting<'a> {
    fn new(metrics: &'a ApiMetrics) -> Self {
        Self {
            metrics,
            route: ApiRoute::Unknown,
            started: Instant::now(),
            recorded: false,
        }
    }

    fn set_route(&mut self, route: ApiRoute) {
        self.route = route;
    }

    fn set_route_if_unknown(&mut self, route: ApiRoute) {
        if self.route == ApiRoute::Unknown {
            self.route = route;
        }
    }

    fn record(&mut self, status: ApiStatus, error_code: Option<&str>) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        self.metrics
            .record_request(self.route, status, error_code, self.started.elapsed());
    }
}

fn classify_route(path: &str) -> ApiRoute {
    match path {
        "/health" => return ApiRoute::Health,
        "/frames" => return ApiRoute::Frames,
        _ => {}
    }
    let Some(rest) = path.strip_prefix("/frames/") else {
        return ApiRoute::Unknown;
    };
    let mut segments = rest.split('/');
    match (segments.next(), segments.next(), segments.next()) {
        (Some(id), Some("image"), None) if !id.is_empty() => ApiRoute::FrameImage,
        (Some(id), Some("raw"), None) if !id.is_empty() => ApiRoute::FrameRaw,
        (Some(id), None, None) if !id.is_empty() => ApiRoute::FrameDetail,
        _ => ApiRoute::Unknown,
    }
}

fn route_from_buffer(buffer: &[u8]) -> ApiRoute {
    let Ok(text) = std::str::from_utf8(buffer) else {
        return ApiRoute::Unknown;
    };
    let line = text.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let _method = parts.next();
    let Some(target) = parts.next() else {
        return ApiRoute::Unknown;
    };
    match split_target(target) {
        Ok((path, _)) => classify_route(path),
        Err(_) => ApiRoute::Unknown,
    }
}

fn handle_connection(mut stream: TcpStream, state: &ApiState, shutdown: &AtomicBool) {
    let io_timeout = WORKER_IO_TIMEOUT.min(state.request_timeout);
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_nodelay(true);
    let deadline = Instant::now() + state.request_timeout;
    let mut accounting = RequestAccounting::new(&state.metrics);
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if shutdown.load(Ordering::Relaxed) {
            return;
        }
        if Instant::now() >= deadline {
            accounting.set_route_if_unknown(route_from_buffer(&buffer));
            let _ = send_error(
                &mut stream,
                "408 Request Timeout",
                "",
                "request_timeout",
                "request timed out",
                shutdown,
                state.request_timeout,
                &mut accounting,
            );
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_REQUEST_BYTES {
                    accounting.set_route_if_unknown(route_from_buffer(&buffer));
                    let _ = send_error(
                        &mut stream,
                        "431 Request Header Fields Too Large",
                        "",
                        "request_too_large",
                        "request headers too large",
                        shutdown,
                        state.request_timeout,
                        &mut accounting,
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
        accounting.set_route_if_unknown(route_from_buffer(&buffer));
        let _ = send_error(
            &mut stream,
            "400 Bad Request",
            "",
            "bad_request",
            "incomplete request",
            shutdown,
            state.request_timeout,
            &mut accounting,
        );
        return;
    };
    let Ok(request) = std::str::from_utf8(&buffer[..header_end]) else {
        let _ = send_error(
            &mut stream,
            "400 Bad Request",
            "",
            "bad_request",
            "malformed request",
            shutdown,
            state.request_timeout,
            &mut accounting,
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
        || !matches!(version, Some("HTTP/1.0") | Some("HTTP/1.1"))
    {
        accounting.set_route_if_unknown(route_from_buffer(&buffer));
        let _ = send_error(
            &mut stream,
            "400 Bad Request",
            "",
            "bad_request",
            "malformed request line",
            shutdown,
            state.request_timeout,
            &mut accounting,
        );
        return;
    }
    let method = method.unwrap_or_default();
    let target = target.unwrap_or_default();
    if let Ok((path, _)) = split_target(target) {
        accounting.set_route(classify_route(path));
    }
    if method != "GET" {
        let _ = send_error(
            &mut stream,
            "405 Method Not Allowed",
            "Allow: GET\r\n",
            "method_not_allowed",
            "only GET is supported",
            shutdown,
            state.request_timeout,
            &mut accounting,
        );
        return;
    }
    let (path, query) = match split_target(target) {
        Ok(value) => value,
        Err(message) => {
            let _ = send_error(
                &mut stream,
                "400 Bad Request",
                "",
                "bad_request",
                message,
                shutdown,
                state.request_timeout,
                &mut accounting,
            );
            return;
        }
    };
    accounting.set_route(classify_route(path));
    let range_header = parse_range_header(request);
    let _ = handle_get(
        &mut stream,
        state,
        shutdown,
        path,
        query,
        range_header,
        &mut accounting,
    );
}

fn parse_range_header(request: &str) -> std::result::Result<Option<&str>, &'static str> {
    let mut range = None;
    for line in request.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("range") {
            if range.is_some() {
                return Err("duplicate Range header");
            }
            range = Some(value.trim());
        }
    }
    Ok(range)
}

fn split_target(target: &str) -> std::result::Result<(&str, &str), &'static str> {
    if !target.starts_with('/') {
        return Err("request target must start with /");
    }
    if target.contains('#') {
        return Err("request target must not contain a fragment");
    }
    Ok(match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    })
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    frames: u64,
    detections: u64,
}

#[derive(Serialize)]
struct FrameListResponse<'a> {
    frames: &'a [FrameSummary],
    limit: usize,
    offset: u64,
    count: usize,
    has_more: bool,
    next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
}

#[derive(Serialize)]
struct CamerasResponse {
    cameras: Vec<CameraSummary>,
}

#[derive(Serialize)]
struct LabelsResponse {
    labels: Vec<String>,
}

#[derive(Serialize)]
struct ConfigResponse<'a> {
    config: &'a Config,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

fn handle_get(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    path: &str,
    query: &str,
    range_header: std::result::Result<Option<&str>, &'static str>,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    if path == "/health" {
        let pairs = match parse_query(query) {
            Ok(pairs) => pairs,
            Err(message) => {
                return send_error(
                    stream,
                    "400 Bad Request",
                    "",
                    "invalid_query",
                    &message,
                    shutdown,
                    state.request_timeout,
                    accounting,
                );
            }
        };
        if !pairs.is_empty() {
            return send_error(
                stream,
                "400 Bad Request",
                "",
                "invalid_query",
                "this endpoint accepts no query parameters",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        return respond_health(stream, state, shutdown, accounting);
    }

    if path == "/frames" {
        let pairs = match parse_query(query) {
            Ok(pairs) => pairs,
            Err(message) => {
                return send_error(
                    stream,
                    "400 Bad Request",
                    "",
                    "invalid_query",
                    &message,
                    shutdown,
                    state.request_timeout,
                    accounting,
                );
            }
        };
        let filter = match parse_frames_query(&pairs, state) {
            Ok(filter) => filter,
            Err(message) => {
                return send_error(
                    stream,
                    "400 Bad Request",
                    "",
                    "invalid_query",
                    &message,
                    shutdown,
                    state.request_timeout,
                    accounting,
                );
            }
        };
        return respond_frames(stream, state, shutdown, &filter, accounting);
    }

    if path == "/config" {
        let pairs = match parse_query(query) {
            Ok(pairs) => pairs,
            Err(message) => {
                return send_error(
                    stream,
                    "400 Bad Request",
                    "",
                    "invalid_query",
                    &message,
                    shutdown,
                    state.request_timeout,
                    accounting,
                );
            }
        };
        if !pairs.is_empty() {
            return send_error(
                stream,
                "400 Bad Request",
                "",
                "invalid_query",
                "this endpoint accepts no query parameters",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        return respond_config(stream, state, shutdown, accounting);
    }

    if path == "/cameras" || path == "/labels" {
        let pairs = match parse_query(query) {
            Ok(pairs) => pairs,
            Err(message) => {
                return send_error(
                    stream,
                    "400 Bad Request",
                    "",
                    "invalid_query",
                    &message,
                    shutdown,
                    state.request_timeout,
                    accounting,
                );
            }
        };
        if !pairs.is_empty() {
            return send_error(
                stream,
                "400 Bad Request",
                "",
                "invalid_query",
                "this endpoint accepts no query parameters",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        if path == "/cameras" {
            return respond_cameras(stream, state, shutdown, accounting);
        }
        return respond_labels(stream, state, shutdown, accounting);
    }

    if is_ui_path(path) {
        if !state.serve_ui {
            return send_error(
                stream,
                "404 Not Found",
                "",
                "not_found",
                "route not found",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        let pairs = match parse_query(query) {
            Ok(pairs) => pairs,
            Err(message) => {
                let headers = ui_security_headers();
                return send_error(
                    stream,
                    "400 Bad Request",
                    &headers,
                    "invalid_query",
                    &message,
                    shutdown,
                    state.request_timeout,
                    accounting,
                );
            }
        };
        if !pairs.is_empty() {
            let headers = ui_security_headers();
            return send_error(
                stream,
                "400 Bad Request",
                &headers,
                "invalid_query",
                "this endpoint accepts no query parameters",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        let Some(asset) = find_embedded_asset(path) else {
            let headers = ui_security_headers();
            return send_error(
                stream,
                "404 Not Found",
                &headers,
                "not_found",
                "route not found",
                shutdown,
                state.request_timeout,
                accounting,
            );
        };
        return send_ui_asset(stream, asset, shutdown, state.request_timeout, accounting);
    }

    if let Some(rest) = path.strip_prefix("/frames/") {
        let segments: Vec<&str> = rest.split('/').collect();
        match segments.as_slice() {
            [id_value, action] if !id_value.is_empty() && matches!(*action, "image" | "raw") => {
                if !state.serve_images {
                    return send_error(
                        stream,
                        "404 Not Found",
                        "",
                        "not_found",
                        "route not found",
                        shutdown,
                        state.request_timeout,
                        accounting,
                    );
                }
                let raw = *action == "raw";
                let id = match parse_frame_id(id_value) {
                    Ok(id) => id,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_id",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                let pairs = match parse_query(query) {
                    Ok(pairs) => pairs,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_query",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                if !pairs.is_empty() {
                    return send_error(
                        stream,
                        "400 Bad Request",
                        "",
                        "invalid_query",
                        "this endpoint accepts no query parameters",
                        shutdown,
                        state.request_timeout,
                        accounting,
                    );
                }
                let range = match range_header {
                    Ok(value) => value,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "X-Content-Type-Options: nosniff\r\n",
                            "invalid_range",
                            message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                return respond_frame_image(stream, state, shutdown, accounting, id, raw, range);
            }
            [id_value, action] if !id_value.is_empty() && *action == "neighbors" => {
                let id = match parse_frame_id(id_value) {
                    Ok(id) => id,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_id",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                let pairs = match parse_query(query) {
                    Ok(pairs) => pairs,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_query",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                let context_query = match parse_frame_context_query(&pairs) {
                    Ok(context_query) => context_query,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_query",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                return respond_frame_context(
                    stream,
                    state,
                    shutdown,
                    accounting,
                    id,
                    &context_query,
                );
            }
            [id_value] if !id_value.is_empty() => {
                let id = match parse_frame_id(id_value) {
                    Ok(id) => id,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_id",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                let pairs = match parse_query(query) {
                    Ok(pairs) => pairs,
                    Err(message) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "",
                            "invalid_query",
                            &message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                };
                if !pairs.is_empty() {
                    return send_error(
                        stream,
                        "400 Bad Request",
                        "",
                        "invalid_query",
                        "this endpoint accepts no query parameters",
                        shutdown,
                        state.request_timeout,
                        accounting,
                    );
                }
                return respond_frame_detail(stream, state, shutdown, id, accounting);
            }
            _ => {}
        }
    }

    send_error(
        stream,
        "404 Not Found",
        "",
        "not_found",
        "route not found",
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn respond_health(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let frames = match index.frame_count() {
        Ok(frames) => frames,
        Err(error) => {
            eprintln!(
                "pharus: api: cannot count frames in {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let detections = match index.detection_count() {
        Ok(detections) => detections,
        Err(error) => {
            eprintln!(
                "pharus: api: cannot count detections in {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let response = HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        frames,
        detections,
    };
    send_json(
        stream,
        "200 OK",
        "",
        &response,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn respond_cameras(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let cameras = match index.camera_summaries() {
        Ok(cameras) => cameras,
        Err(error) => {
            eprintln!(
                "pharus: api: camera summary query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let response = CamerasResponse { cameras };
    send_json(
        stream,
        "200 OK",
        "",
        &response,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn respond_config(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let Some(config) = state.config.as_ref() else {
        return send_error(
            stream,
            "404 Not Found",
            "",
            "not_found",
            "configuration unavailable",
            shutdown,
            state.request_timeout,
            accounting,
        );
    };
    let response = ConfigResponse { config };
    send_json(
        stream,
        "200 OK",
        "",
        &response,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn respond_labels(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let labels = match index.labels() {
        Ok(labels) => labels,
        Err(error) => {
            eprintln!(
                "pharus: api: label query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let response = LabelsResponse { labels };
    send_json(
        stream,
        "200 OK",
        "",
        &response,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn ui_security_headers() -> String {
    format!(
        "Content-Security-Policy: {UI_CSP}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-cache\r\n"
    )
}

fn send_ui_asset(
    stream: &mut TcpStream,
    asset: &EmbeddedAsset,
    shutdown: &AtomicBool,
    timeout: Duration,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    accounting.record(ApiStatus::Ok, None);
    let headers = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         {}\
         Connection: close\r\n\
         \r\n",
        asset.content_type,
        asset.body.len(),
        ui_security_headers()
    );
    let deadline = Instant::now() + timeout;
    write_all_with_deadline(stream, headers.as_bytes(), shutdown, deadline)?;
    for chunk in asset.body.chunks(IMAGE_CHUNK_BYTES) {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "api UI response interrupted",
            ));
        }
        write_all_with_deadline(stream, chunk, shutdown, deadline)?;
    }
    let _ = stream.flush();
    Ok(())
}

fn respond_frames(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    filter: &FrameQuery,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let page = match index.query_frames(filter) {
        Ok(page) => page,
        Err(error) => {
            eprintln!(
                "pharus: api: frame query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let next_cursor = if page.has_more {
        page.frames
            .last()
            .and_then(|frame| encode_cursor(frame, filter.sort))
    } else {
        None
    };
    let response = FrameListResponse {
        frames: &page.frames,
        limit: filter.limit,
        offset: filter.offset,
        count: page.frames.len(),
        has_more: page.has_more,
        next_cursor,
        total: page.total,
    };
    send_json(
        stream,
        "200 OK",
        "",
        &response,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn respond_frame_detail(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    id: i64,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let detail = match index.frame_detail(id) {
        Ok(detail) => detail,
        Err(error) => {
            eprintln!(
                "pharus: api: frame detail query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let Some(detail) = detail else {
        let message = format!("frame {id} not found");
        return send_error(
            stream,
            "404 Not Found",
            "",
            "not_found",
            &message,
            shutdown,
            state.request_timeout,
            accounting,
        );
    };
    send_json(
        stream,
        "200 OK",
        "",
        &detail,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn respond_frame_context(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    accounting: &mut RequestAccounting<'_>,
    id: i64,
    query: &FrameContextQuery,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let context = match index.frame_context(id, query) {
        Ok(context) => context,
        Err(error) => {
            eprintln!(
                "pharus: api: frame context query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    let Some(context) = context else {
        let message = format!("frame {id} not found");
        return send_error(
            stream,
            "404 Not Found",
            "",
            "not_found",
            &message,
            shutdown,
            state.request_timeout,
            accounting,
        );
    };
    send_json(
        stream,
        "200 OK",
        "",
        &context,
        shutdown,
        state.request_timeout,
        accounting,
    )
}

fn is_safe_path_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains("..")
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
        && !value.chars().any(char::is_control)
}

fn resolve_safe_image_file(
    output_root: &Path,
    camera_id: &str,
    filename: &str,
) -> std::result::Result<(File, u64), String> {
    if !is_safe_camera_id(camera_id)
        || !is_safe_path_component(camera_id)
        || !is_safe_path_component(filename)
    {
        return Err("frame image path is not safe".to_string());
    }
    let camera_dir = output_root.join(camera_id);
    let directory_metadata =
        fs::symlink_metadata(&camera_dir).map_err(|_| "frame image not found".to_string())?;
    if !directory_metadata.file_type().is_dir() {
        return Err("frame image path is not safe".to_string());
    }
    let canonical_camera_dir =
        fs::canonicalize(&camera_dir).map_err(|_| "frame image not found".to_string())?;
    if canonical_camera_dir.parent() != Some(output_root) {
        return Err("frame image path is not safe".to_string());
    }
    let target = canonical_camera_dir.join(filename);
    let target_metadata =
        fs::symlink_metadata(&target).map_err(|_| "frame image not found".to_string())?;
    if !target_metadata.file_type().is_file() {
        return Err("frame image is not a regular file".to_string());
    }
    let canonical_target =
        fs::canonicalize(&target).map_err(|_| "frame image not found".to_string())?;
    if canonical_target.parent() != Some(canonical_camera_dir.as_path())
        || !canonical_target.starts_with(output_root)
    {
        return Err("frame image path is not safe".to_string());
    }
    let file = File::open(&canonical_target).map_err(|_| "frame image not found".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "frame image not found".to_string())?;
    if !metadata.is_file() {
        return Err("frame image is not a regular file".to_string());
    }
    Ok((file, metadata.len()))
}

enum RangeHeaderError {
    Malformed(&'static str),
    Unsatisfiable,
}

fn parse_byte_range(
    value: &str,
    length: u64,
) -> std::result::Result<Option<(u64, u64)>, RangeHeaderError> {
    let Some(spec) = value.strip_prefix("bytes=") else {
        return Err(RangeHeaderError::Malformed(
            "only bytes Range requests are supported",
        ));
    };
    if spec.contains(',') {
        return Err(RangeHeaderError::Malformed(
            "multiple byte ranges are not supported",
        ));
    }
    let Some((start_text, end_text)) = spec.split_once('-') else {
        return Err(RangeHeaderError::Malformed("Range header is malformed"));
    };
    if start_text.is_empty() && end_text.is_empty() {
        return Err(RangeHeaderError::Malformed("Range header is malformed"));
    }
    if !start_text.bytes().all(|byte| byte.is_ascii_digit())
        || !end_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(RangeHeaderError::Malformed("Range header is malformed"));
    }
    let parse = |text: &str| {
        text.parse::<u64>()
            .map_err(|_| RangeHeaderError::Malformed("Range header is out of range"))
    };
    if length == 0 {
        return Err(RangeHeaderError::Unsatisfiable);
    }
    let (start, end) = if start_text.is_empty() {
        let suffix = parse(end_text)?;
        if suffix == 0 {
            return Err(RangeHeaderError::Unsatisfiable);
        }
        (length.saturating_sub(suffix), length - 1)
    } else {
        let start = parse(start_text)?;
        if start >= length {
            return Err(RangeHeaderError::Unsatisfiable);
        }
        let end = if end_text.is_empty() {
            length - 1
        } else {
            let end = parse(end_text)?;
            if end < start {
                return Err(RangeHeaderError::Unsatisfiable);
            }
            end.min(length - 1)
        };
        (start, end)
    };
    Ok(Some((start, end)))
}

fn respond_frame_image(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    accounting: &mut RequestAccounting<'_>,
    id: i64,
    raw: bool,
    range_header: Option<&str>,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout, accounting);
    };
    let frame = match index.frame_file(id) {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            let message = format!("frame {id} not found");
            return send_error(
                stream,
                "404 Not Found",
                "",
                "not_found",
                &message,
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        Err(error) => {
            eprintln!(
                "pharus: api: frame file query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout, accounting);
        }
    };
    if !is_safe_camera_id(&frame.camera_id) || !is_safe_path_component(&frame.camera_id) {
        return send_error(
            stream,
            "404 Not Found",
            "",
            "not_found",
            "frame image path is not safe",
            shutdown,
            state.request_timeout,
            accounting,
        );
    }
    let filename = if raw {
        let Some(raw_filename) = frame.raw_filename.as_deref() else {
            let message = format!("frame {id} has no raw image");
            return send_error(
                stream,
                "404 Not Found",
                "",
                "not_found",
                &message,
                shutdown,
                state.request_timeout,
                accounting,
            );
        };
        if parse_frame_name(&frame.filename).is_none()
            || parse_raw_frame_name(raw_filename).is_none()
            || !is_safe_path_component(raw_filename)
        {
            return send_error(
                stream,
                "404 Not Found",
                "",
                "not_found",
                "frame image path is not safe",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        raw_filename.to_string()
    } else {
        if parse_frame_name(&frame.filename).is_none() || !is_safe_path_component(&frame.filename) {
            return send_error(
                stream,
                "404 Not Found",
                "",
                "not_found",
                "frame image path is not safe",
                shutdown,
                state.request_timeout,
                accounting,
            );
        }
        frame.filename.clone()
    };
    let Some(output_root) = state.output_root.as_deref() else {
        return send_error(
            stream,
            "404 Not Found",
            "",
            "not_found",
            "frame image not found",
            shutdown,
            state.request_timeout,
            accounting,
        );
    };
    match resolve_safe_image_file(output_root, &frame.camera_id, &filename) {
        Ok((file, length)) => {
            let range = match range_header {
                Some(value) => match parse_byte_range(value, length) {
                    Ok(range) => range,
                    Err(RangeHeaderError::Malformed(message)) => {
                        return send_error(
                            stream,
                            "400 Bad Request",
                            "X-Content-Type-Options: nosniff\r\n",
                            "invalid_range",
                            message,
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                    Err(RangeHeaderError::Unsatisfiable) => {
                        let headers = format!(
                            "Accept-Ranges: bytes\r\n\
                             Content-Range: bytes */{length}\r\n\
                             X-Content-Type-Options: nosniff\r\n"
                        );
                        return send_error(
                            stream,
                            "416 Range Not Satisfiable",
                            &headers,
                            "range_not_satisfiable",
                            "requested range is not satisfiable",
                            shutdown,
                            state.request_timeout,
                            accounting,
                        );
                    }
                },
                None => None,
            };
            send_image_response(
                stream,
                file,
                length,
                range,
                shutdown,
                state.request_timeout,
                accounting,
            )
        }
        Err(message) => send_error(
            stream,
            "404 Not Found",
            "",
            "not_found",
            &message,
            shutdown,
            state.request_timeout,
            accounting,
        ),
    }
}

fn send_image_response(
    stream: &mut TcpStream,
    mut file: File,
    length: u64,
    range: Option<(u64, u64)>,
    shutdown: &AtomicBool,
    timeout: Duration,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let (status, content_length, range_headers, remaining) = match range {
        Some((start, end)) => {
            accounting.record(ApiStatus::PartialContent, None);
            file.seek(SeekFrom::Start(start))?;
            (
                "206 Partial Content",
                end - start + 1,
                format!("Content-Range: bytes {start}-{end}/{length}\r\n"),
                end - start + 1,
            )
        }
        None => {
            accounting.record(ApiStatus::Ok, None);
            ("200 OK", length, String::new(), length)
        }
    };
    let headers = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {JPEG_CONTENT_TYPE}\r\n\
         Content-Length: {content_length}\r\n\
         Accept-Ranges: bytes\r\n\
         {range_headers}\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\
         \r\n"
    );
    let deadline = Instant::now() + timeout;
    write_all_with_deadline(stream, headers.as_bytes(), shutdown, deadline)?;
    let mut buffer = vec![0u8; IMAGE_CHUNK_BYTES];
    let mut remaining = remaining;
    while remaining > 0 {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "api image response interrupted",
            ));
        }
        let want = remaining.min(buffer.len() as u64) as usize;
        let read = match file.read(&mut buffer[..want]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "frame image ended early",
                ))
            }
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        write_all_with_deadline(stream, &buffer[..read], shutdown, deadline)?;
        remaining -= read as u64;
    }
    let _ = stream.flush();
    Ok(())
}

fn open_reader(state: &ApiState) -> Option<SqliteIndex> {
    match SqliteIndex::open_read_only(&state.database_path) {
        Ok(index) => Some(index),
        Err(error) => {
            eprintln!(
                "pharus: api: cannot open SQLite index read-only at {}: {error:#}",
                state.database_path.display()
            );
            None
        }
    }
}

fn send_internal_error(
    stream: &mut TcpStream,
    shutdown: &AtomicBool,
    timeout: Duration,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    send_error(
        stream,
        "500 Internal Server Error",
        "",
        "internal_error",
        "internal API error",
        shutdown,
        timeout,
        accounting,
    )
}

fn parse_query(query: &str) -> std::result::Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    if query.is_empty() {
        return Ok(pairs);
    }
    let mut seen = HashSet::new();
    for part in query.split('&') {
        if part.is_empty() {
            return Err("empty query parameter".to_string());
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(format!("query parameter {part:?} is missing '='"));
        };
        let key = percent_decode(key)?;
        let value = percent_decode(value)?;
        if key.is_empty() {
            return Err("query parameter name must not be empty".to_string());
        }
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate query parameter {key:?}"));
        }
        pairs.push((key, value));
    }
    Ok(pairs)
}

fn percent_decode(input: &str) -> std::result::Result<String, String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("invalid percent-encoding in query".to_string());
                }
                let high = hex_value(bytes[index + 1])
                    .ok_or_else(|| "invalid percent-encoding in query".to_string())?;
                let low = hex_value(bytes[index + 2])
                    .ok_or_else(|| "invalid percent-encoding in query".to_string())?;
                decoded.push((high << 4) | low);
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).map_err(|_| "query value is not valid UTF-8".to_string())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_frame_sort(value: &str) -> std::result::Result<FrameSort, String> {
    match value {
        "newest" => Ok(FrameSort::Newest),
        "oldest" => Ok(FrameSort::Oldest),
        _ => Err("sort must be newest or oldest".to_string()),
    }
}

fn parse_bool_param(name: &str, value: &str) -> std::result::Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("{name} must be true or false")),
    }
}

fn parse_frames_query(
    pairs: &[(String, String)],
    state: &ApiState,
) -> std::result::Result<FrameQuery, String> {
    let mut camera_id = None;
    let mut label = None;
    let mut from_unix_ns = None;
    let mut to_unix_ns = None;
    let mut limit = state.default_limit;
    let mut offset = None;
    let mut cursor_value = None;
    let mut sort = FrameSort::Newest;
    let mut include_total = false;
    for (key, value) in pairs {
        match key.as_str() {
            "camera" => {
                if value.is_empty() {
                    return Err("camera must not be empty".to_string());
                }
                camera_id = Some(value.clone());
            }
            "label" => {
                if value.is_empty() {
                    return Err("label must not be empty".to_string());
                }
                label = Some(value.clone());
            }
            "from_unix_ns" => {
                from_unix_ns = Some(parse_timestamp_param("from_unix_ns", value)?);
            }
            "to_unix_ns" => {
                to_unix_ns = Some(parse_timestamp_param("to_unix_ns", value)?);
            }
            "limit" => {
                let parsed = parse_u64_param("limit", value)?;
                let parsed =
                    usize::try_from(parsed).map_err(|_| "limit is out of range".to_string())?;
                if parsed == 0 || parsed > state.max_limit {
                    return Err(format!("limit must be between 1 and {}", state.max_limit));
                }
                limit = parsed;
            }
            "offset" => {
                let parsed = parse_u64_param("offset", value)?;
                if parsed > MAX_API_OFFSET {
                    return Err(format!("offset must be between 0 and {MAX_API_OFFSET}"));
                }
                offset = Some(parsed);
            }
            "cursor" => {
                if value.is_empty() {
                    return Err("cursor must not be empty".to_string());
                }
                if value.len() > MAX_API_CURSOR_BYTES {
                    return Err(format!(
                        "cursor must be at most {MAX_API_CURSOR_BYTES} bytes"
                    ));
                }
                cursor_value = Some(value.clone());
            }
            "sort" => {
                sort = parse_frame_sort(value)?;
            }
            "include_total" => {
                include_total = parse_bool_param("include_total", value)?;
            }
            other => return Err(format!("unknown query parameter {other:?}")),
        }
    }
    if let (Some(from), Some(to)) = (from_unix_ns, to_unix_ns) {
        if from > to {
            return Err("from_unix_ns must not exceed to_unix_ns".to_string());
        }
    }
    let cursor = match cursor_value {
        Some(value) => {
            if offset.is_some() {
                return Err("cursor and offset are mutually exclusive".to_string());
            }
            let cursor = decode_cursor(&value)?;
            if cursor.sort != sort {
                return Err("cursor does not match sort".to_string());
            }
            Some(cursor)
        }
        None => None,
    };
    let offset = if cursor.is_some() {
        0
    } else {
        offset.unwrap_or(0)
    };
    Ok(FrameQuery {
        camera_id,
        label,
        from_unix_ns,
        to_unix_ns,
        limit,
        offset,
        cursor,
        sort,
        include_total,
    })
}

fn parse_frame_context_query(
    pairs: &[(String, String)],
) -> std::result::Result<FrameContextQuery, String> {
    let mut camera_id = None;
    let mut label = None;
    let mut from_unix_ns = None;
    let mut to_unix_ns = None;
    let mut sort = FrameSort::Newest;
    for (key, value) in pairs {
        match key.as_str() {
            "camera" => {
                if value.is_empty() {
                    return Err("camera must not be empty".to_string());
                }
                camera_id = Some(value.clone());
            }
            "label" => {
                if value.is_empty() {
                    return Err("label must not be empty".to_string());
                }
                label = Some(value.clone());
            }
            "from_unix_ns" => {
                from_unix_ns = Some(parse_timestamp_param("from_unix_ns", value)?);
            }
            "to_unix_ns" => {
                to_unix_ns = Some(parse_timestamp_param("to_unix_ns", value)?);
            }
            "sort" => {
                sort = parse_frame_sort(value)?;
            }
            other => return Err(format!("unknown query parameter {other:?}")),
        }
    }
    if let (Some(from), Some(to)) = (from_unix_ns, to_unix_ns) {
        if from > to {
            return Err("from_unix_ns must not exceed to_unix_ns".to_string());
        }
    }
    Ok(FrameContextQuery {
        camera_id,
        label,
        from_unix_ns,
        to_unix_ns,
        sort,
    })
}

fn encode_cursor(frame: &FrameSummary, sort: FrameSort) -> Option<String> {
    let camera = frame.camera_id.as_bytes();
    let filename = frame.filename.as_bytes();
    let camera_len = u32::try_from(camera.len()).ok()?;
    let filename_len = u32::try_from(filename.len()).ok()?;
    let (version, prefix) = match sort {
        FrameSort::Newest => (CURSOR_VERSION, CURSOR_PREFIX),
        FrameSort::Oldest => (SORTED_CURSOR_VERSION, SORTED_CURSOR_PREFIX),
    };
    let mut payload = Vec::with_capacity(1 + 8 + 4 + camera.len() + 4 + filename.len());
    payload.push(version);
    payload.extend_from_slice(&frame.timestamp_unix_ns.to_be_bytes());
    payload.extend_from_slice(&camera_len.to_be_bytes());
    payload.extend_from_slice(camera);
    payload.extend_from_slice(&filename_len.to_be_bytes());
    payload.extend_from_slice(filename);
    let encoded = format!("{prefix}{}", base64_url_encode(&payload));
    (encoded.len() <= MAX_API_CURSOR_BYTES).then_some(encoded)
}

fn decode_cursor(value: &str) -> std::result::Result<FrameCursor, String> {
    if value.is_empty() {
        return Err("cursor must not be empty".to_string());
    }
    if value.len() > MAX_API_CURSOR_BYTES {
        return Err(format!(
            "cursor must be at most {MAX_API_CURSOR_BYTES} bytes"
        ));
    }
    let (encoded, expected_version, sort) = if let Some(encoded) = value.strip_prefix(CURSOR_PREFIX)
    {
        (encoded, CURSOR_VERSION, FrameSort::Newest)
    } else if let Some(encoded) = value.strip_prefix(SORTED_CURSOR_PREFIX) {
        (encoded, SORTED_CURSOR_VERSION, FrameSort::Oldest)
    } else {
        return Err("cursor is not a supported version".to_string());
    };
    let bytes = base64_url_decode(encoded).ok_or_else(|| "cursor is malformed".to_string())?;
    let mut rest = bytes.as_slice();
    let Some((&version, remaining)) = rest.split_first() else {
        return Err("cursor is malformed".to_string());
    };
    rest = remaining;
    if version != expected_version {
        return Err("cursor is not a supported version".to_string());
    }
    let timestamp_bytes = take_cursor_bytes(&mut rest, 8)?;
    let timestamp_unix_ns = u64::from_be_bytes(
        timestamp_bytes
            .try_into()
            .map_err(|_| "cursor is malformed".to_string())?,
    );
    if timestamp_unix_ns > i64::MAX as u64 {
        return Err("cursor is malformed".to_string());
    }
    let camera_len_bytes = take_cursor_bytes(&mut rest, 4)?;
    let camera_len = u32::from_be_bytes(
        camera_len_bytes
            .try_into()
            .map_err(|_| "cursor is malformed".to_string())?,
    ) as usize;
    let camera_bytes = take_cursor_bytes(&mut rest, camera_len)?;
    let camera_id = std::str::from_utf8(camera_bytes)
        .map_err(|_| "cursor is malformed".to_string())?
        .to_string();
    let filename_len_bytes = take_cursor_bytes(&mut rest, 4)?;
    let filename_len = u32::from_be_bytes(
        filename_len_bytes
            .try_into()
            .map_err(|_| "cursor is malformed".to_string())?,
    ) as usize;
    let filename_bytes = take_cursor_bytes(&mut rest, filename_len)?;
    let filename = std::str::from_utf8(filename_bytes)
        .map_err(|_| "cursor is malformed".to_string())?
        .to_string();
    if !rest.is_empty()
        || camera_id.is_empty()
        || filename.is_empty()
        || camera_id.chars().any(char::is_control)
        || filename.chars().any(char::is_control)
    {
        return Err("cursor is malformed".to_string());
    }
    Ok(FrameCursor {
        timestamp_unix_ns,
        camera_id,
        filename,
        sort,
    })
}

fn take_cursor_bytes<'a>(
    bytes: &mut &'a [u8],
    count: usize,
) -> std::result::Result<&'a [u8], String> {
    if bytes.len() < count {
        return Err("cursor is malformed".to_string());
    }
    let (head, tail) = bytes.split_at(count);
    *bytes = tail;
    Ok(head)
}

fn base64_url_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        match chunk.len() {
            1 => {
                out.push(ALPHABET[(b0 >> 2) as usize] as char);
                out.push(ALPHABET[((b0 & 0x03) << 4) as usize] as char);
            }
            2 => {
                let b1 = u32::from(chunk[1]);
                out.push(ALPHABET[(b0 >> 2) as usize] as char);
                out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
                out.push(ALPHABET[((b1 & 0x0f) << 2) as usize] as char);
            }
            _ => {
                let b1 = u32::from(chunk[1]);
                let b2 = u32::from(chunk[2]);
                out.push(ALPHABET[(b0 >> 2) as usize] as char);
                out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
                out.push(ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
                out.push(ALPHABET[(b2 & 0x3f) as usize] as char);
            }
        }
    }
    out
}

fn base64_url_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut index = 0;
    while index < bytes.len() {
        let remaining = bytes.len() - index;
        let c0 = base64_url_value(bytes[index])?;
        let c1 = base64_url_value(bytes[index + 1])?;
        if remaining >= 4 {
            let c2 = base64_url_value(bytes[index + 2])?;
            let c3 = base64_url_value(bytes[index + 3])?;
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
            out.push((c2 << 6) | c3);
            index += 4;
        } else if remaining == 3 {
            let c2 = base64_url_value(bytes[index + 2])?;
            if (c2 & 0x03) != 0 {
                return None;
            }
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
            index += 3;
        } else {
            if (c1 & 0x0f) != 0 {
                return None;
            }
            out.push((c0 << 2) | (c1 >> 4));
            index += 2;
        }
    }
    Some(out)
}

fn base64_url_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn parse_u64_param(name: &str, value: &str) -> std::result::Result<u64, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{name} must be a non-negative integer"));
    }
    value
        .parse::<u64>()
        .map_err(|_| format!("{name} is out of range"))
}

fn parse_timestamp_param(name: &str, value: &str) -> std::result::Result<u64, String> {
    let parsed = parse_u64_param(name, value)?;
    if parsed > i64::MAX as u64 {
        return Err(format!("{name} is out of range"));
    }
    Ok(parsed)
}

fn parse_frame_id(value: &str) -> std::result::Result<i64, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("frame id must be a positive integer".to_string());
    }
    let parsed = value
        .parse::<u64>()
        .map_err(|_| "frame id is out of range".to_string())?;
    if parsed == 0 || parsed > i64::MAX as u64 {
        return Err("frame id is out of range".to_string());
    }
    Ok(parsed as i64)
}

#[allow(clippy::too_many_arguments)]
fn send_json<T: Serialize>(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &str,
    body: &T,
    shutdown: &AtomicBool,
    timeout: Duration,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(body).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("cannot serialize API response: {error}"),
        )
    })?;
    accounting.record(ApiStatus::from_http_status(status), None);
    write_json_response(stream, status, extra_headers, &bytes, shutdown, timeout)
}

#[allow(clippy::too_many_arguments)]
fn send_error(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &str,
    code: &str,
    message: &str,
    shutdown: &AtomicBool,
    timeout: Duration,
    accounting: &mut RequestAccounting<'_>,
) -> io::Result<()> {
    let body = ErrorResponse {
        error: ErrorBody { code, message },
    };
    let bytes = serde_json::to_vec(&body).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("cannot serialize API error: {error}"),
        )
    })?;
    accounting.record(ApiStatus::from_http_status(status), Some(code));
    write_json_response(stream, status, extra_headers, &bytes, shutdown, timeout)
}

fn write_json_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &str,
    body: &[u8],
    shutdown: &AtomicBool,
    timeout: Duration,
) -> io::Result<()> {
    let headers = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {JSON_CONTENT_TYPE}\r\n\
         Content-Length: {}\r\n\
         {extra_headers}\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let mut response = headers.into_bytes();
    response.extend_from_slice(body);
    let deadline = Instant::now() + timeout;
    write_all_with_deadline(stream, &response, shutdown, deadline)?;
    let _ = stream.flush();
    Ok(())
}

fn write_all_with_deadline(
    stream: &mut TcpStream,
    bytes: &[u8],
    shutdown: &AtomicBool,
    deadline: Instant,
) -> io::Result<()> {
    let mut written = 0usize;
    while written < bytes.len() {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "api response interrupted",
            ));
        }
        match stream.write(&bytes[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "API client stopped accepting bytes",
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::DaemonEvent;
    use crate::index::{IndexService, IndexedFrame};
    use crate::metadata::{BoxMetadata, Detection, NormalizedBox};
    use crate::pipeline::format_utc_timestamp;
    use std::time::UNIX_EPOCH;

    fn detection(label: &str, class_id: u32, score: f32) -> Detection {
        Detection {
            label: label.to_string(),
            class_id,
            score,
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
        }
    }

    fn timestamp(nanos: u64) -> String {
        format_utc_timestamp(UNIX_EPOCH + Duration::from_nanos(nanos))
    }

    fn frame(
        camera_id: &str,
        filename: &str,
        timestamp_unix_ns: u64,
        detections: Vec<Detection>,
    ) -> IndexedFrame {
        IndexedFrame {
            camera_id: camera_id.to_string(),
            filename: filename.to_string(),
            raw_filename: None,
            timestamp_unix_ns,
            timestamp: timestamp(timestamp_unix_ns),
            width: 640,
            height: 360,
            detections,
        }
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state/api.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let frames = [
            frame(
                "cam0",
                "frame00000001.jpg",
                1_700_000_000_000_000_000,
                vec![detection("person", 0, 0.9), detection("car", 2, 0.8)],
            ),
            frame(
                "cam1",
                "frame00000001.jpg",
                1_700_000_000_000_000_000,
                vec![detection("person", 0, 0.7)],
            ),
            frame(
                "cam0",
                "frame00000002.jpg",
                1_700_000_001_000_000_000,
                vec![detection("dog", 16, 0.6)],
            ),
            frame(
                "cam2",
                "frame00000003.jpg",
                1_700_000_002_000_000_000,
                vec![],
            ),
        ];
        for frame in &frames {
            index.record_frame(frame).unwrap();
        }
        drop(index);
        (directory, path)
    }

    fn config() -> ApiConfig {
        ApiConfig {
            enabled: true,
            bind: "127.0.0.1:0".to_string(),
            max_connections: 8,
            request_timeout_ms: 1000,
            default_limit: 2,
            max_limit: 5,
            serve_images: false,
            serve_ui: false,
        }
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

    fn split_response(response: &str) -> (&str, serde_json::Value) {
        let (headers, body) = response
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("response has no header terminator: {response}"));
        let body: serde_json::Value = serde_json::from_str(body)
            .unwrap_or_else(|error| panic!("invalid JSON ({error}): {body}"));
        (headers, body)
    }

    fn content_length_ok(response: &str) -> bool {
        let Some((headers, body)) = response.split_once("\r\n\r\n") else {
            return false;
        };
        let expected = headers.lines().find_map(|line| {
            line.strip_prefix("Content-Length: ")
                .and_then(|value| value.trim().parse::<usize>().ok())
        });
        expected == Some(body.len())
    }

    fn assert_error(response: &str, status: &str, code: &str) {
        let (headers, body) = split_response(response);
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {status}\r\n")),
            "{response}"
        );
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        assert_eq!(body["error"]["code"], code, "{body}");
        assert!(body["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()));
    }

    #[test]
    fn endpoint_serves_health_frame_list_filters_pagination_and_detail() {
        let (directory, path) = fixture();
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let address = server.local_addr();

        let response = send_request(address, b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(content_length_ok(&response));
        let (headers, body) = split_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        assert_eq!(body["status"], "ok");
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["frames"], 4);
        assert_eq!(body["detections"], 4);

        let response = send_request(address, b"GET /frames HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(content_length_ok(&response));
        let (_, body) = split_response(&response);
        assert_eq!(body["limit"], 2);
        assert_eq!(body["offset"], 0);
        assert_eq!(body["count"], 2);
        assert_eq!(body["has_more"], true);
        let frames = body["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["camera_id"], "cam2");
        assert_eq!(frames[0]["filename"], "frame00000003.jpg");
        assert_eq!(frames[0]["raw_filename"], serde_json::Value::Null);
        assert_eq!(frames[0]["width"], 640);
        assert_eq!(frames[0]["height"], 360);
        assert_eq!(frames[0]["detection_count"], 0);
        assert!(frames[0]["timestamp"]
            .as_str()
            .is_some_and(|timestamp| timestamp.ends_with('Z')));
        assert!(frames[0]["timestamp_unix_ns"].as_u64().is_some());
        assert!(frames[0]["id"].as_i64().is_some());
        assert_eq!(frames[1]["camera_id"], "cam0");
        assert_eq!(frames[1]["filename"], "frame00000002.jpg");
        assert_eq!(frames[1]["detection_count"], 1);

        let response = send_request(
            address,
            b"GET /frames?limit=2&offset=2 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        assert_eq!(body["limit"], 2);
        assert_eq!(body["offset"], 2);
        assert_eq!(body["count"], 2);
        assert_eq!(body["has_more"], false);
        let frames = body["frames"].as_array().unwrap();
        assert_eq!(frames[0]["camera_id"], "cam0");
        assert_eq!(frames[0]["filename"], "frame00000001.jpg");
        assert_eq!(frames[0]["detection_count"], 2);
        assert_eq!(frames[1]["camera_id"], "cam1");
        let older_id = frames[0]["id"].as_i64().unwrap();

        let response = send_request(
            address,
            b"GET /frames?camera=cam0 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        let frames = body["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["filename"], "frame00000002.jpg");
        assert_eq!(frames[1]["filename"], "frame00000001.jpg");

        let response = send_request(
            address,
            b"GET /frames?label=person HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        let frames = body["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["camera_id"], "cam0");
        assert_eq!(frames[0]["detection_count"], 2);
        assert_eq!(frames[1]["camera_id"], "cam1");

        let response = send_request(
            address,
            b"GET /frames?camera=cam%30&label=person HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        let frames = body["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["filename"], "frame00000001.jpg");

        let response = send_request(
            address,
            b"GET /frames?from_unix_ns=1700000000000000001&to_unix_ns=1700000001000000000 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        let frames = body["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["filename"], "frame00000002.jpg");

        let response = send_request(
            address,
            format!("GET /frames/{older_id} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert!(content_length_ok(&response));
        let (headers, body) = split_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert_eq!(body["id"], older_id);
        assert_eq!(body["camera_id"], "cam0");
        assert_eq!(body["filename"], "frame00000001.jpg");
        assert_eq!(body["detections"].as_array().unwrap().len(), 2);
        assert_eq!(body["detections"][0]["label"], "person");
        assert_eq!(body["detections"][0]["box"]["x"], 1);
        assert_eq!(body["detections"][0]["normalized_box"]["xmin"], 0.1);
        assert_eq!(body["detections"][1]["label"], "car");

        let response = send_request(
            address,
            b"GET /frames/999 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "404 Not Found", "not_found");
        server.stop();
    }

    #[test]
    fn endpoint_rejects_bad_methods_routes_queries_and_large_requests() {
        let (directory, path) = fixture();
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let address = server.local_addr();

        let response = send_request(address, b"POST /frames HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        assert!(response.contains("Allow: GET\r\n"), "{response}");

        let response = send_request(
            address,
            b"DELETE /health HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");

        for path in ["/nope", "/frames/", "/frames/1/extra"] {
            let response = send_request(
                address,
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "404 Not Found", "not_found");
        }

        for id in ["abc", "0", "-1", "9223372036854775808"] {
            let response = send_request(
                address,
                format!("GET /frames/{id} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_id");
        }

        let malformed_requests: [&[u8]; 5] = [
            b"this is not http\r\n\r\n",
            b"GET /health\r\n\r\n",
            b"GET /health HTTP/2.0\r\n\r\n",
            b"GET /health HTTP/1.1 extra\r\n\r\n",
            b"GET /health HTTP/1.1\r\nHost: \xff\r\n\r\n",
        ];
        for request in malformed_requests {
            let response = send_request(address, request);
            assert_error(&response, "400 Bad Request", "bad_request");
        }

        let invalid_queries = [
            "/frames?limit=0",
            "/frames?limit=6",
            "/frames?limit=abc",
            "/frames?offset=1000001",
            "/frames?camera=cam0&camera=cam1",
            "/frames?unknown=1",
            "/frames?camera=",
            "/frames?label=",
            "/frames?limit",
            "/frames?from_unix_ns=2&to_unix_ns=1",
            "/frames?from_unix_ns=9223372036854775808",
            "/frames?camera=%ZZ",
            "/frames??limit=1",
            "/health?limit=1",
            "/frames/1?limit=1",
        ];
        for path in invalid_queries {
            let response = send_request(
                address,
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_query");
        }

        let response = send_request(
            address,
            b"GET /frames?limit=5 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        assert_eq!(body["count"], 4);
        assert_eq!(body["limit"], 5);
        assert_eq!(body["has_more"], false);

        let oversized = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nX-Large: {}\r\n\r\n",
            "a".repeat(9000)
        );
        let response = send_request(address, oversized.as_bytes());
        assert_error(
            &response,
            "431 Request Header Fields Too Large",
            "request_too_large",
        );

        let incomplete = {
            let mut stream = TcpStream::connect(address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .write_all(b"GET /health HTTP/1.1\r\nHost: localhost")
                .unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };
        assert_error(&incomplete, "400 Bad Request", "bad_request");
        server.stop();
    }

    #[test]
    fn slow_clients_are_isolated_and_shutdown_is_prompt() {
        let (directory, path) = fixture();
        let mut api = config();
        api.request_timeout_ms = 2000;
        let server = ApiServer::start(&path, directory.path(), &api).unwrap();
        let address = server.local_addr();

        let mut slow = TcpStream::connect(address).unwrap();
        slow.write_all(b"GET /health HTTP/1.1\r\nHost: ").unwrap();

        let started = Instant::now();
        let response = send_request(address, b"GET /health HTTP/1.1\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a slow client delayed another request"
        );

        let started = Instant::now();
        server.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "API shutdown blocked on a slow client"
        );
        drop(slow);
    }

    #[test]
    fn request_timeout_returns_a_json_error_and_connection_limit_drops_excess_clients() {
        let (directory, path) = fixture();
        let mut api = config();
        api.max_connections = 1;
        api.request_timeout_ms = 250;
        let server = ApiServer::start(&path, directory.path(), &api).unwrap();
        let address = server.local_addr();
        let metrics = server.metrics();

        let mut slow = TcpStream::connect(address).unwrap();
        slow.write_all(b"GET /health HTTP/1.1\r\nHost: ").unwrap();
        std::thread::sleep(Duration::from_millis(50));

        let mut excess = TcpStream::connect(address).unwrap();
        excess
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        excess
            .set_write_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let _ = excess.write_all(b"GET /health HTTP/1.1\r\n\r\n");
        let mut excess_response = Vec::new();
        let _ = excess.read_to_end(&mut excess_response);
        assert!(
            !String::from_utf8_lossy(&excess_response).starts_with("HTTP/1.1 200 OK"),
            "the connection limit did not reject the excess client"
        );

        slow.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut timed_out = String::new();
        slow.read_to_string(&mut timed_out).unwrap();
        assert_error(&timed_out, "408 Request Timeout", "request_timeout");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections != 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let snapshot = metrics.snapshot();
        assert_eq!(api_request_count(&snapshot, "health", "408"), 1);
        assert!(snapshot.connection_limit_rejections_total >= 1);
        assert_eq!(snapshot.active_connections, 0);
        server.stop();
    }

    #[test]
    fn bind_failure_and_unusable_indexes_fail_clearly_without_creating_a_database() {
        let (directory, path) = fixture();
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = occupied.local_addr().unwrap();
        let mut api = config();
        api.bind = address.to_string();
        let error = match ApiServer::start(&path, directory.path(), &api) {
            Ok(_) => panic!("API listener bound an already occupied address"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("cannot bind API listener"), "{message}");
        assert!(message.contains(&address.to_string()), "{message}");

        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.sqlite3");
        let error = match ApiServer::start(&missing, directory.path(), &config()) {
            Ok(_) => panic!("API accepted a missing SQLite index"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("read-only"), "{message}");
        assert!(
            message.contains(&missing.display().to_string()),
            "{message}"
        );
        assert!(!missing.exists());
        assert!(ApiServer::start(directory.path(), directory.path(), &config()).is_err());
    }

    #[test]
    fn api_queries_tolerate_a_concurrent_wal_writer_without_blocking_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("concurrent.sqlite3");
        let service = IndexService::start(&path).unwrap();
        let handle = service.handle();
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let address = server.local_addr();

        handle.submit(&DaemonEvent::FrameSaved {
            camera_id: "cam0".to_string(),
            filename: "frame00000001.jpg".to_string(),
            raw_filename: None,
            timestamp_unix_ns: 1_700_000_000_000_000_000,
            width: 640,
            height: 360,
            detections: vec![detection("person", 0, 0.9)],
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut first_id = None;
        while Instant::now() < deadline {
            let response =
                send_request(address, b"GET /frames HTTP/1.1\r\nHost: localhost\r\n\r\n");
            if response.starts_with("HTTP/1.1 200 OK\r\n") {
                let (_, body) = split_response(&response);
                if let Some(frame) = body["frames"].as_array().and_then(|frames| frames.first()) {
                    first_id = frame["id"].as_i64();
                    if first_id.is_some() {
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let first_id = first_id.expect("API did not see the indexed frame");

        let handles: Vec<_> = (0..4)
            .map(|_| {
                thread::spawn(move || {
                    for _ in 0..4 {
                        let response = send_request(
                            address,
                            format!("GET /frames/{first_id} HTTP/1.1\r\nHost: localhost\r\n\r\n")
                                .as_bytes(),
                        );
                        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
                    }
                })
            })
            .collect();
        handle.submit(&DaemonEvent::FrameSaved {
            camera_id: "cam0".to_string(),
            filename: "frame00000002.jpg".to_string(),
            raw_filename: None,
            timestamp_unix_ns: 1_700_000_001_000_000_000,
            width: 640,
            height: 360,
            detections: vec![detection("car", 2, 0.8)],
        });
        for handle in handles {
            handle.join().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && handle.counters().frames_indexed < 2 {
            std::thread::sleep(Duration::from_millis(25));
        }
        let counters = handle.counters();
        assert_eq!(counters.frames_indexed, 2);
        assert_eq!(counters.errors, 0);
        assert_eq!(counters.dropped_total, 0);

        let response = send_request(
            address,
            b"GET /frames?limit=5 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (_, body) = split_response(&response);
        assert_eq!(body["count"], 2);
        server.stop();
        service.stop();
    }

    fn config_with_serve_images(serve_images: bool) -> ApiConfig {
        let mut api = config();
        api.serve_images = serve_images;
        api
    }

    fn config_with_ui(serve_ui: bool) -> ApiConfig {
        let mut api = config();
        api.serve_ui = serve_ui;
        api
    }

    fn send_request_bytes(address: SocketAddr, request: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        response
    }

    fn split_binary_response(response: &[u8]) -> (String, Vec<u8>) {
        let position = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("response has no header terminator: {:?}", response));
        let headers = String::from_utf8(response[..position].to_vec()).unwrap();
        (headers, response[position + 4..].to_vec())
    }

    fn assert_binary_error(response: &[u8], status: &str, code: &str) {
        let (headers, body) = split_binary_response(response);
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {status}\r\n")),
            "{headers}"
        );
        assert!(
            headers.contains("Content-Type: application/json; charset=utf-8"),
            "{headers}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&body).expect("API error body is not JSON");
        assert_eq!(body["error"]["code"], code, "{body}");
        assert!(body["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()));
    }

    fn create_image_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, i64, i64) {
        let directory = tempfile::tempdir().unwrap();
        let output_root = directory.path().join("detections");
        let camera_dir = output_root.join("cam0");
        fs::create_dir_all(&camera_dir).unwrap();
        let annotated: Vec<u8> = (0..200_000usize).map(|index| (index % 251) as u8).collect();
        let raw: Vec<u8> = (0..200_000usize)
            .map(|index| ((index * 7 + 3) % 251) as u8)
            .collect();
        fs::write(camera_dir.join("frame00000001.jpg"), &annotated).unwrap();
        fs::write(camera_dir.join("frame00000001_raw.jpg"), &raw).unwrap();
        fs::write(camera_dir.join("frame00000002.jpg"), b"frame-two-bytes").unwrap();
        let path = directory.path().join("state/api.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let mut first = frame(
            "cam0",
            "frame00000001.jpg",
            1_700_000_001_000_000_000,
            vec![detection("person", 0, 0.9)],
        );
        first.raw_filename = Some("frame00000001_raw.jpg".to_string());
        index.record_frame(&first).unwrap();
        index
            .record_frame(&frame(
                "cam0",
                "frame00000002.jpg",
                1_700_000_000_000_000_000,
                vec![],
            ))
            .unwrap();
        drop(index);
        (directory, path, output_root, 1, 2)
    }

    fn get_json(address: SocketAddr, path: &str) -> (String, serde_json::Value) {
        let response = send_request(
            address,
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        let (headers, body) = split_response(&response);
        (headers.to_string(), body)
    }

    fn api_request_count(
        snapshot: &crate::metrics::ApiMetricsSnapshot,
        route: &str,
        status: &str,
    ) -> u64 {
        snapshot
            .requests
            .iter()
            .find(|metric| metric.route == route && metric.status == status)
            .map(|metric| metric.value)
            .unwrap_or_else(|| panic!("missing API metric series route={route} status={status}"))
    }

    #[test]
    fn image_routes_serve_annotated_and_raw_jpeg_bytes_and_report_missing_frames() {
        let (directory, path, output_root, first_id, second_id) = create_image_fixture();
        {
            let mut index = SqliteIndex::open(&path).unwrap();
            index
                .record_frame(&frame(
                    "cam0",
                    "frame00000003.jpg",
                    1_700_000_002_000_000_000,
                    vec![],
                ))
                .unwrap();
            index
                .record_frame(&frame(
                    "cam0",
                    "frame00000004.jpg",
                    1_700_000_003_000_000_000,
                    vec![],
                ))
                .unwrap();
            assert!(index.remove_frame("cam0", "frame00000004.jpg").unwrap());
        }
        let server =
            ApiServer::start(&path, &output_root, &config_with_serve_images(true)).unwrap();
        let address = server.local_addr();
        let annotated = fs::read(output_root.join("cam0/frame00000001.jpg")).unwrap();
        let raw = fs::read(output_root.join("cam0/frame00000001_raw.jpg")).unwrap();

        let response = send_request_bytes(
            address,
            format!("GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        let (headers, body) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(
            headers.contains("Content-Type: image/jpeg\r\n"),
            "{headers}"
        );
        assert!(
            headers.contains(&format!("Content-Length: {}\r\n", annotated.len())),
            "{headers}"
        );
        assert!(headers.contains("Connection: close"), "{headers}");
        assert_eq!(body, annotated);

        let response = send_request_bytes(
            address,
            format!("GET /frames/{first_id}/raw HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        let (headers, body) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(
            headers.contains("Content-Type: image/jpeg\r\n"),
            "{headers}"
        );
        assert!(
            headers.contains(&format!("Content-Length: {}\r\n", raw.len())),
            "{headers}"
        );
        assert_eq!(body, raw);

        let response = send_request_bytes(
            address,
            format!("GET /frames/{second_id}/raw HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert_binary_error(&response, "404 Not Found", "not_found");

        let response = send_request_bytes(
            address,
            b"GET /frames/999/image HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_binary_error(&response, "404 Not Found", "not_found");

        let response = send_request_bytes(
            address,
            b"GET /frames/3/image HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_binary_error(&response, "404 Not Found", "not_found");

        let response = send_request_bytes(
            address,
            b"GET /frames/4/image HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_binary_error(&response, "404 Not Found", "not_found");
        assert!(directory.path().exists());
        server.stop();
    }

    #[test]
    fn image_routes_reject_unsafe_paths_symlinks_sidecars_and_non_regular_files() {
        let directory = tempfile::tempdir().unwrap();
        let output_root = directory.path().join("detections");
        let camera_dir = output_root.join("cam0");
        fs::create_dir_all(&camera_dir).unwrap();
        let outside = directory.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.jpg"), b"outside-secret-bytes").unwrap();
        let outside_camera = directory.path().join("outside-cam");
        fs::create_dir_all(&outside_camera).unwrap();
        fs::write(
            outside_camera.join("frame00000001.jpg"),
            b"outside-frame-bytes",
        )
        .unwrap();
        fs::write(
            camera_dir.join("frame00000001.json"),
            b"sidecar-secret-bytes",
        )
        .unwrap();
        fs::write(camera_dir.join("secret.jpg"), b"arbitrary-secret-bytes").unwrap();
        std::os::unix::fs::symlink(
            outside.join("secret.jpg"),
            camera_dir.join("frame00000009.jpg"),
        )
        .unwrap();
        fs::create_dir_all(camera_dir.join("frame00000010.jpg")).unwrap();
        std::os::unix::fs::symlink(&outside_camera, output_root.join("camlink")).unwrap();

        let path = directory.path().join("state/api.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let mut rows: Vec<IndexedFrame> = Vec::new();
        for (camera_id, filename, raw) in [
            ("cam0", "../secret.jpg", None),
            ("cam0", "sub/frame00000001.jpg", None),
            ("cam0", "frame00000001.jpg\0", None),
            ("cam0", "frame00000001.json", None),
            ("cam0", "secret.jpg", None),
            ("cam0", "frame00000009.jpg", None),
            ("cam0", "frame00000010.jpg", None),
            ("cam0", "frame00000011.jpg", None),
            ("cam0", "frame00000012.jpg", Some("../secret.jpg")),
            ("cam0", "frame00000013.jpg", Some("frame00000001.json")),
            ("camlink", "frame00000001.jpg", None),
        ] {
            let mut entry = frame(camera_id, filename, 1_700_000_000_000_000_000, vec![]);
            entry.raw_filename = raw.map(str::to_string);
            index.record_frame(&entry).unwrap();
            rows.push(entry);
        }
        drop(index);
        let reader = SqliteIndex::open_read_only(&path).unwrap();
        let all = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 50,
                offset: 0,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        let mut ids = std::collections::HashMap::new();
        for summary in &all.frames {
            ids.insert(
                (summary.camera_id.clone(), summary.filename.clone()),
                summary.id,
            );
        }
        let server =
            ApiServer::start(&path, &output_root, &config_with_serve_images(true)).unwrap();
        let address = server.local_addr();

        for (camera_id, filename, _) in [
            ("cam0", "../secret.jpg", ()),
            ("cam0", "sub/frame00000001.jpg", ()),
            ("cam0", "frame00000001.jpg\0", ()),
            ("cam0", "frame00000001.json", ()),
            ("cam0", "secret.jpg", ()),
            ("cam0", "frame00000009.jpg", ()),
            ("cam0", "frame00000010.jpg", ()),
            ("cam0", "frame00000011.jpg", ()),
            ("camlink", "frame00000001.jpg", ()),
        ] {
            let id = ids[&(camera_id.to_string(), filename.to_string())];
            let response = send_request_bytes(
                address,
                format!("GET /frames/{id}/image HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_binary_error(&response, "404 Not Found", "not_found");
            let (_, body) = split_binary_response(&response);
            let text = String::from_utf8_lossy(&body);
            assert!(!text.contains("outside-secret"), "{text}");
            assert!(!text.contains("sidecar-secret"), "{text}");
            assert!(!text.contains("arbitrary-secret"), "{text}");
            assert!(!text.contains("outside-frame"), "{text}");
        }

        for (filename, raw) in [
            ("frame00000012.jpg", "../secret.jpg"),
            ("frame00000013.jpg", "frame00000001.json"),
        ] {
            let id = ids[&("cam0".to_string(), filename.to_string())];
            let response = send_request_bytes(
                address,
                format!("GET /frames/{id}/raw HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_binary_error(&response, "404 Not Found", "not_found");
            let (_, body) = split_binary_response(&response);
            let text = String::from_utf8_lossy(&body);
            assert!(!text.contains(raw), "{text}");
        }
        server.stop();
    }

    #[test]
    fn disabled_image_routes_return_404_without_requiring_or_touching_the_output_root() {
        let (directory, path) = fixture();
        let missing_output_root = directory.path().join("missing-output-root");
        let mut api = config();
        assert!(!api.serve_images);
        api.bind = "127.0.0.1:0".to_string();
        let server = ApiServer::start(&path, &missing_output_root, &api).unwrap();
        let address = server.local_addr();

        let (_, frames) = get_json(address, "/frames?limit=1");
        let id = frames["frames"][0]["id"].as_i64().unwrap();
        for route in [
            format!("/frames/{id}/image"),
            format!("/frames/{id}/raw?x=1"),
            "/frames/abc/image".to_string(),
            "/frames/0/raw".to_string(),
        ] {
            let (headers, body) = get_json(address, &route);
            assert!(
                headers.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "{headers}"
            );
            assert_eq!(body["error"]["code"], "not_found", "{body}");
        }
        let response = send_request(
            address,
            format!("POST /frames/{id}/image HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        assert!(!missing_output_root.exists());
        server.stop();
    }

    #[test]
    fn image_routes_are_get_only_and_reject_query_parameters_and_bad_ids() {
        let (_directory, path, output_root, id, _) = create_image_fixture();
        let server =
            ApiServer::start(&path, &output_root, &config_with_serve_images(true)).unwrap();
        let address = server.local_addr();

        for route in [
            format!("/frames/{id}/image?x=1"),
            format!("/frames/{id}/raw?limit=1"),
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_query");
        }
        for route in [
            "/frames/abc/image".to_string(),
            "/frames/0/raw".to_string(),
            "/frames/-1/image".to_string(),
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_id");
        }
        for route in [
            format!("/frames/{id}/image/"),
            format!("/frames/{id}/image/extra"),
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "404 Not Found", "not_found");
        }
        let response = send_request(
            address,
            format!("POST /frames/{id}/image HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        assert!(response.contains("Allow: GET\r\n"), "{response}");
        server.stop();
    }

    #[test]
    fn image_serving_startup_requires_a_usable_output_root() {
        let (directory, path) = fixture();
        let mut api = config();
        api.serve_images = true;
        let missing = directory.path().join("missing-root");
        let error = match ApiServer::start(&path, &missing, &api) {
            Ok(_) => panic!("API image serving accepted a missing output root"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("output.root"), "{message}");
        assert!(
            message.contains(&missing.display().to_string()),
            "{message}"
        );

        let file_root = directory.path().join("output-file");
        fs::write(&file_root, b"not a directory").unwrap();
        let error = match ApiServer::start(&path, &file_root, &api) {
            Ok(_) => panic!("API image serving accepted a file output root"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("output.root"), "{message}");
        assert!(message.contains("directory"), "{message}");
    }

    #[test]
    fn slow_image_clients_time_out_and_shutdown_promptly() {
        let directory = tempfile::tempdir().unwrap();
        let output_root = directory.path().join("detections");
        let camera_dir = output_root.join("cam0");
        fs::create_dir_all(&camera_dir).unwrap();
        let image_path = camera_dir.join("frame00000001.jpg");
        fs::write(&image_path, vec![0x5Au8; 8 * 1024 * 1024]).unwrap();
        let path = directory.path().join("state/api.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        index
            .record_frame(&frame(
                "cam0",
                "frame00000001.jpg",
                1_700_000_000_000_000_000,
                vec![],
            ))
            .unwrap();
        drop(index);
        let mut api = config_with_serve_images(true);
        api.request_timeout_ms = 200;
        api.max_connections = 2;
        let server = ApiServer::start(&path, &output_root, &api).unwrap();
        let address = server.local_addr();
        let metrics = server.metrics();

        let mut slow = TcpStream::connect(address).unwrap();
        slow.write_all(b"GET /frames/1/image HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(metrics.snapshot().active_connections >= 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections != 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(metrics.snapshot().active_connections, 0);

        let mut slow_shutdown = TcpStream::connect(address).unwrap();
        slow_shutdown
            .write_all(b"GET /frames/1/image HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(metrics.snapshot().active_connections >= 1);
        let started = Instant::now();
        server.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "API shutdown blocked on a slow image client"
        );
        drop(slow);
        drop(slow_shutdown);
    }

    #[test]
    fn api_metrics_count_routes_statuses_errors_and_image_responses() {
        let (directory, path, output_root, first_id, _) = create_image_fixture();
        let server =
            ApiServer::start(&path, &output_root, &config_with_serve_images(true)).unwrap();
        let address = server.local_addr();
        let metrics = server.metrics();
        let mut expected_requests = 0u64;

        let response = send_request(address, b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        expected_requests += 1;

        let response = send_request(address, b"GET /frames HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        expected_requests += 1;

        let response = send_request(
            address,
            format!("GET /frames/{first_id} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        expected_requests += 1;

        let response = send_request_bytes(
            address,
            format!("GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        expected_requests += 1;

        let response = send_request_bytes(
            address,
            format!("GET /frames/{first_id}/raw HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        expected_requests += 1;

        let response = send_request_bytes(
            address,
            b"GET /frames/999/image HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_binary_error(&response, "404 Not Found", "not_found");
        expected_requests += 1;

        let response = send_request_bytes(
            address,
            b"GET /frames/abc/image HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_binary_error(&response, "400 Bad Request", "invalid_id");
        expected_requests += 1;

        let response = send_request(
            address,
            b"GET /frames?limit=0 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "400 Bad Request", "invalid_query");
        expected_requests += 1;

        let response = send_request(address, b"POST /frames HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        expected_requests += 1;

        let oversized = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nX-Large: {}\r\n\r\n",
            "a".repeat(9000)
        );
        let response = send_request(address, oversized.as_bytes());
        assert_error(
            &response,
            "431 Request Header Fields Too Large",
            "request_too_large",
        );
        expected_requests += 1;

        let response = send_request(address, b"this is not http\r\n\r\n");
        assert_error(&response, "400 Bad Request", "bad_request");
        expected_requests += 1;

        fs::remove_file(&path).unwrap();
        let response = send_request(address, b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_error(&response, "500 Internal Server Error", "internal_error");
        expected_requests += 1;

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections != 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let snapshot = metrics.snapshot();
        assert_eq!(api_request_count(&snapshot, "health", "200"), 1);
        assert_eq!(api_request_count(&snapshot, "health", "431"), 1);
        assert_eq!(api_request_count(&snapshot, "health", "500"), 1);
        assert_eq!(api_request_count(&snapshot, "frames", "200"), 1);
        assert_eq!(api_request_count(&snapshot, "frames", "400"), 1);
        assert_eq!(api_request_count(&snapshot, "frames", "405"), 1);
        assert_eq!(api_request_count(&snapshot, "frame_detail", "200"), 1);
        assert_eq!(api_request_count(&snapshot, "frame_image", "200"), 1);
        assert_eq!(api_request_count(&snapshot, "frame_image", "404"), 1);
        assert_eq!(api_request_count(&snapshot, "frame_image", "400"), 1);
        assert_eq!(api_request_count(&snapshot, "frame_raw", "200"), 1);
        assert_eq!(api_request_count(&snapshot, "unknown", "400"), 1);
        assert_eq!(snapshot.query_errors_total, 2);
        assert_eq!(snapshot.internal_errors_total, 1);
        assert_eq!(snapshot.active_connections, 0);
        assert_eq!(snapshot.query_duration_count, expected_requests);
        assert!(snapshot.query_duration_sum_nanos > 0);
        let total: u64 = snapshot.requests.iter().map(|metric| metric.value).sum();
        assert_eq!(total, expected_requests);
        assert!(directory.path().exists());
        server.stop();
    }

    #[test]
    fn api_metrics_exposed_only_through_the_metrics_endpoint_when_running() {
        use crate::events::event_channel;
        use crate::metrics::{MetricsServer, MetricsStore};

        let (directory, path) = fixture();
        let (publisher, _receiver) = event_channel(8);
        let store = MetricsStore::from_publisher(["cam0".to_string()], &publisher);
        let metrics_server =
            MetricsServer::start(store.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let api_server = ApiServer::start_with_metrics(
            &path,
            directory.path(),
            &config_with_serve_images(false),
            store.api_metrics(),
        )
        .unwrap();
        let api_address = api_server.local_addr();

        let response = send_request(
            api_address,
            b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        let response = send_request(
            api_address,
            b"GET /frames?limit=0 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 400 Bad Request\r\n"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && api_server.metrics().snapshot().active_connections != 0 {
            std::thread::sleep(Duration::from_millis(10));
        }

        let metrics_address = metrics_server.local_addr();
        let body = send_request(
            metrics_address,
            b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(body.starts_with("HTTP/1.1 200 OK\r\n"), "{body}");
        assert!(
            body.contains("pharus_api_requests_total{route=\"health\",status=\"200\"} 1"),
            "{body}"
        );
        assert!(
            body.contains("pharus_api_requests_total{route=\"frames\",status=\"400\"} 1"),
            "{body}"
        );
        assert!(
            body.contains("pharus_api_requests_total{route=\"frame_image\",status=\"200\"} 0"),
            "{body}"
        );
        assert!(body.contains("pharus_api_active_connections 0"), "{body}");
        assert!(
            body.contains("pharus_api_connection_rejections_total{reason=\"connection_limit\"} 0"),
            "{body}"
        );
        assert!(
            body.contains("pharus_api_connection_rejections_total{reason=\"spawn\"} 0"),
            "{body}"
        );
        assert!(body.contains("pharus_api_query_errors_total 1"), "{body}");
        assert!(
            body.contains("pharus_api_internal_errors_total 0"),
            "{body}"
        );
        assert!(
            body.contains("pharus_api_query_duration_seconds_count 2"),
            "{body}"
        );
        assert!(
            body.contains("pharus_camera_up{camera=\"cam0\"} 0"),
            "{body}"
        );
        assert!(body.contains("pharus_metrics_requests_total 1"), "{body}");
        assert!(!body.contains("limit=0"), "{body}");
        assert!(!body.contains("/frames?"), "{body}");
        api_server.stop();
        metrics_server.stop();
    }

    #[test]
    fn cursor_encoding_is_versioned_url_safe_and_rejects_malformed_inputs() {
        let summary = FrameSummary {
            id: 7,
            camera_id: "cam0".to_string(),
            filename: "frame00000001.jpg".to_string(),
            raw_filename: None,
            timestamp: "2023-11-14T22:13:20.000000000Z".to_string(),
            timestamp_unix_ns: 1_700_000_000_000_000_000,
            width: 640,
            height: 360,
            detection_count: 0,
        };
        let cursor = encode_cursor(&summary, FrameSort::Newest).unwrap();
        assert!(cursor.starts_with("v1."));
        assert!(cursor.len() <= MAX_API_CURSOR_BYTES);
        assert!(cursor[3..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
        assert!(!cursor.contains('+') && !cursor.contains('/') && !cursor.contains('='));
        let decoded = decode_cursor(&cursor).unwrap();
        assert_eq!(
            decoded,
            FrameCursor {
                timestamp_unix_ns: summary.timestamp_unix_ns,
                camera_id: summary.camera_id,
                filename: summary.filename,
                sort: FrameSort::Newest,
            }
        );

        for malformed in [
            String::new(),
            "v1.".to_string(),
            "v2.AAAA".to_string(),
            "v1.AAAA".to_string(),
            "v1.***".to_string(),
            format!("v1.{}", "A".repeat(MAX_API_CURSOR_BYTES)),
            format!("v1.{}", "A".repeat(MAX_API_CURSOR_BYTES + 1)),
        ] {
            assert!(
                decode_cursor(&malformed).is_err(),
                "accepted malformed cursor {malformed:?}"
            );
        }
    }

    fn traverse_api_cursor(address: SocketAddr, filter_query: &str, limit: usize) -> Vec<i64> {
        let mut path = if filter_query.is_empty() {
            format!("/frames?limit={limit}")
        } else {
            format!("/frames?{filter_query}&limit={limit}")
        };
        let mut ids = Vec::new();
        let mut pages = 0;
        loop {
            let (headers, body) = get_json(address, &path);
            assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
            assert_eq!(body["limit"].as_u64(), Some(limit as u64));
            assert_eq!(body["offset"].as_u64(), Some(0));
            let frames = body["frames"].as_array().unwrap();
            assert_eq!(body["count"].as_u64(), Some(frames.len() as u64));
            for frame in frames {
                ids.push(frame["id"].as_i64().unwrap());
            }
            if body["has_more"].as_bool().unwrap() {
                let cursor = body["next_cursor"].as_str().unwrap();
                assert!(cursor.starts_with("v1."));
                assert!(cursor[3..]
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
                path = if filter_query.is_empty() {
                    format!("/frames?limit={limit}&cursor={cursor}")
                } else {
                    format!("/frames?{filter_query}&limit={limit}&cursor={cursor}")
                };
                pages += 1;
                assert!(pages < 20, "cursor traversal did not terminate");
            } else {
                assert_eq!(body["next_cursor"], serde_json::Value::Null);
                break;
            }
        }
        ids
    }

    fn cursor_api_fixture() -> (tempfile::TempDir, PathBuf, ApiServer, Vec<i64>) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state/cursor.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let frames = [
            frame(
                "cam0",
                "frame00000001.jpg",
                1_000,
                vec![detection("person", 0, 0.9)],
            ),
            frame(
                "cam0",
                "frame00000002.jpg",
                1_000,
                vec![detection("person", 0, 0.8), detection("car", 2, 0.7)],
            ),
            frame(
                "cam1",
                "frame00000001.jpg",
                1_000,
                vec![detection("dog", 16, 0.6)],
            ),
            frame(
                "cam0",
                "frame00000003.jpg",
                2_000,
                vec![detection("person", 0, 0.95)],
            ),
            frame(
                "cam1",
                "frame00000002.jpg",
                2_000,
                vec![detection("car", 2, 0.75)],
            ),
            frame("cam2", "frame00000001.jpg", 3_000, vec![]),
        ];
        let mut expected = Vec::new();
        for entry in &frames {
            index.record_frame(entry).unwrap();
            let summary = reader_summary(&path, &entry.camera_id, &entry.filename);
            expected.push(summary);
        }
        drop(index);
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        (directory, path, server, expected)
    }

    fn reader_summary(path: &Path, camera_id: &str, filename: &str) -> i64 {
        let reader = SqliteIndex::open_read_only(path).unwrap();
        let page = reader
            .query_frames(&FrameQuery {
                camera_id: Some(camera_id.to_string()),
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 100,
                offset: 0,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        page.frames
            .iter()
            .find(|frame| frame.filename == filename)
            .map(|frame| frame.id)
            .unwrap()
    }

    #[test]
    fn cursor_pagination_traverses_ties_filters_and_pruned_cursor_rows() {
        let (directory, path, server, mut expected) = cursor_api_fixture();
        let address = server.local_addr();
        expected.sort_by(|left, right| {
            let left_frame = {
                let reader = SqliteIndex::open_read_only(&path).unwrap();
                reader
                    .query_frames(&FrameQuery {
                        camera_id: None,
                        label: None,
                        from_unix_ns: None,
                        to_unix_ns: None,
                        limit: 100,
                        offset: 0,
                        cursor: None,

                        sort: FrameSort::Newest,
                        include_total: false,
                    })
                    .unwrap()
                    .frames
                    .into_iter()
                    .find(|frame| frame.id == *left)
                    .unwrap()
            };
            let right_frame = {
                let reader = SqliteIndex::open_read_only(&path).unwrap();
                reader
                    .query_frames(&FrameQuery {
                        camera_id: None,
                        label: None,
                        from_unix_ns: None,
                        to_unix_ns: None,
                        limit: 100,
                        offset: 0,
                        cursor: None,

                        sort: FrameSort::Newest,
                        include_total: false,
                    })
                    .unwrap()
                    .frames
                    .into_iter()
                    .find(|frame| frame.id == *right)
                    .unwrap()
            };
            right_frame
                .timestamp_unix_ns
                .cmp(&left_frame.timestamp_unix_ns)
                .then_with(|| left_frame.camera_id.cmp(&right_frame.camera_id))
                .then_with(|| left_frame.filename.cmp(&right_frame.filename))
        });
        let expected_ids: Vec<i64> = expected.clone();

        let all_ids = traverse_api_cursor(address, "", 2);
        assert_eq!(all_ids, expected_ids);
        assert_eq!(all_ids.len(), 6);

        let mut offset_ids = Vec::new();
        let mut offset = 0u64;
        loop {
            let path = format!("/frames?limit=2&offset={offset}");
            let (_, body) = get_json(address, &path);
            let frames = body["frames"].as_array().unwrap();
            for frame in frames {
                offset_ids.push(frame["id"].as_i64().unwrap());
            }
            if body["has_more"].as_bool().unwrap() {
                assert!(body["next_cursor"].is_string(), "{body}");
                offset += frames.len() as u64;
            } else {
                assert_eq!(body["next_cursor"], serde_json::Value::Null);
                break;
            }
        }
        assert_eq!(offset_ids, expected_ids);

        let cam0 = traverse_api_cursor(address, "camera=cam0", 1);
        assert_eq!(cam0.len(), 3);
        let persons = traverse_api_cursor(address, "label=person", 1);
        assert_eq!(persons.len(), 3);
        let window = traverse_api_cursor(address, "from_unix_ns=1000&to_unix_ns=2000", 1);
        assert_eq!(window.len(), 5);

        let (_, first_page) = get_json(address, "/frames?limit=2");
        assert_eq!(first_page["has_more"], true);
        let cursor = first_page["next_cursor"].as_str().unwrap().to_string();
        let pruned_id = first_page["frames"][1]["id"].as_i64().unwrap();
        let pruned_camera = first_page["frames"][1]["camera_id"].as_str().unwrap();
        let pruned_filename = first_page["frames"][1]["filename"].as_str().unwrap();
        let mut index = SqliteIndex::open(&path).unwrap();
        assert!(index.remove_frame(pruned_camera, pruned_filename).unwrap());
        drop(index);
        let (_, after_prune) = get_json(address, &format!("/frames?limit=2&cursor={cursor}"));
        let ids: Vec<i64> = after_prune["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| frame["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], expected_ids[2]);
        assert!(!ids.contains(&pruned_id));
        assert!(!ids.contains(&expected_ids[1]));
        assert!(directory.path().exists());
        server.stop();
    }

    #[test]
    fn cursor_queries_reject_malformed_conflicting_and_oversized_cursors() {
        let (directory, _path, server, _) = cursor_api_fixture();
        let address = server.local_addr();
        let (_, first_page) = get_json(address, "/frames?limit=2");
        let cursor = first_page["next_cursor"].as_str().unwrap().to_string();

        let oversized = "a".repeat(MAX_API_CURSOR_BYTES + 1);
        let invalid_queries = [
            "/frames?cursor=".to_string(),
            "/frames?cursor=bad".to_string(),
            "/frames?cursor=v1.".to_string(),
            "/frames?cursor=v2.AAAA".to_string(),
            "/frames?cursor=v1.AAAA".to_string(),
            "/frames?cursor=v1.%21%21".to_string(),
            format!("/frames?cursor={oversized}"),
            format!("/frames?cursor={cursor}&offset=0"),
            format!("/frames?cursor={cursor}&offset=1"),
            format!("/frames?cursor={cursor}&limit=6"),
        ];
        for path in invalid_queries {
            let response = send_request(
                address,
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_query");
        }
        let response = send_request(
            address,
            format!(
                "GET /frames?cursor={cursor}&cursor={cursor} HTTP/1.1\r\nHost: localhost\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_error(&response, "400 Bad Request", "invalid_query");
        assert!(directory.path().exists());
        server.stop();
    }

    #[test]
    fn camera_and_label_helpers_are_ordered_read_only_and_strict() {
        let (directory, path) = fixture();
        let before = fs::read(&path).unwrap();
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let address = server.local_addr();

        let (headers, cameras) = get_json(address, "/cameras");
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        let cameras = cameras["cameras"].as_array().unwrap();
        assert_eq!(cameras.len(), 3);
        assert_eq!(cameras[0]["camera_id"], "cam0");
        assert_eq!(cameras[0]["frame_count"], 2);
        assert_eq!(
            cameras[0]["latest_timestamp_unix_ns"],
            1_700_000_001_000_000_000u64
        );
        assert_eq!(
            cameras[0]["latest_timestamp"],
            timestamp(1_700_000_001_000_000_000)
        );
        assert_eq!(cameras[1]["camera_id"], "cam1");
        assert_eq!(cameras[1]["frame_count"], 1);
        assert_eq!(cameras[2]["camera_id"], "cam2");
        assert_eq!(cameras[2]["frame_count"], 1);

        let (headers, labels) = get_json(address, "/labels");
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        assert_eq!(
            labels["labels"],
            serde_json::json!(["car", "dog", "person"])
        );

        for route in [
            "/cameras?camera=cam0",
            "/cameras?limit=1",
            "/labels?x=1",
            "/labels?limit=1",
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_query");
        }
        for route in ["/cameras", "/labels"] {
            let response = send_request(
                address,
                format!("POST {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
            assert!(response.contains("Allow: GET\r\n"), "{response}");
        }
        assert_eq!(fs::read(&path).unwrap(), before);

        let response = send_request(address, b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        let response = send_request(address, b"GET /frames HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        let response = send_request(
            address,
            b"GET /frames/1 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        server.stop();

        let empty_directory = tempfile::tempdir().unwrap();
        let empty_path = empty_directory.path().join("empty.sqlite3");
        drop(SqliteIndex::open(&empty_path).unwrap());
        let server = ApiServer::start(&empty_path, empty_directory.path(), &config()).unwrap();
        let (_, cameras) = get_json(server.local_addr(), "/cameras");
        assert_eq!(cameras["cameras"], serde_json::json!([]));
        let (_, labels) = get_json(server.local_addr(), "/labels");
        assert_eq!(labels["labels"], serde_json::json!([]));
        fs::remove_file(&empty_path).unwrap();
        let response = send_request(
            server.local_addr(),
            b"GET /cameras HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "500 Internal Server Error", "internal_error");
        server.stop();
    }

    #[test]
    fn config_endpoint_returns_effective_config_read_only_and_is_strict() {
        let (directory, path) = fixture();
        let model = directory.path().join("model.tflite");
        let labels = directory.path().join("labels.txt");
        fs::write(&model, b"model").unwrap();
        fs::write(&labels, b"person\n").unwrap();
        let text = format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.5

[output]
root = "{}"
jpeg_quality = 85
naming = "timestamp"
label_filter = ["person"]

[motion]
enabled = true
analysis_width = 32

[tracking]
enabled = true
max_tracks = 16

[index]
enabled = true
path = "{}"

[api]
enabled = true
bind = "127.0.0.1:0"

[[cameras]]
id = "cam0"
uri = "file:///tmp/clip.mp4"
detect_fps = 2
width = 320
height = 240
loop = true
"#,
            model.display(),
            labels.display(),
            directory.path().display(),
            path.display(),
        );
        let full_config: Config = toml::from_str(&text).unwrap();
        full_config.validate().unwrap();
        let before = fs::read(&path).unwrap();
        let server =
            ApiServer::start_with_config(&path, directory.path(), &full_config.api, &full_config)
                .unwrap();
        let address = server.local_addr();

        let (headers, body) = get_json(address, "/config");
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        let config_json = &body["config"];
        assert_eq!(config_json["detector"]["backend"], "cpu");
        assert_eq!(config_json["detector"]["device"], serde_json::Value::Null);
        assert_eq!(config_json["detector"]["shared_key"], "pharus-detector");
        assert_eq!(config_json["detector"]["gate"], serde_json::Value::Null);
        assert_eq!(config_json["output"]["naming"], "timestamp");
        assert_eq!(
            config_json["output"]["label_filter"],
            serde_json::json!(["person"])
        );
        assert_eq!(
            config_json["output"]["max_files_per_camera"],
            serde_json::Value::Null
        );
        assert_eq!(config_json["motion"]["enabled"], true);
        assert_eq!(config_json["motion"]["analysis_width"], 32);
        assert_eq!(config_json["motion"]["analysis_height"], 48);
        assert_eq!(config_json["tracking"]["max_tracks"], 16);
        assert_eq!(config_json["tracking"]["min_hits"], 2);
        assert_eq!(config_json["api"]["enabled"], true);
        assert_eq!(config_json["cameras"].as_array().unwrap().len(), 1);
        assert_eq!(config_json["cameras"][0]["id"], "cam0");
        assert_eq!(config_json["cameras"][0]["loop"], true);
        assert_eq!(config_json["cameras"][0]["detect_fps"], 2);

        for route in ["/config?x=1", "/config?x"] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_query");
        }
        let response = send_request(address, b"POST /config HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        assert!(response.contains("Allow: GET\r\n"), "{response}");
        assert_eq!(fs::read(&path).unwrap(), before);
        server.stop();

        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let response = send_request(
            server.local_addr(),
            b"GET /config HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "404 Not Found", "not_found");
        server.stop();
    }

    #[test]
    fn ui_routes_serve_embedded_assets_with_security_headers_and_strict_requests() {
        let (directory, path) = fixture();
        let missing_root = directory.path().join("missing-output-root");
        let server = ApiServer::start(&path, &missing_root, &config_with_ui(true)).unwrap();
        let address = server.local_addr();

        let expected_csp = "Content-Security-Policy: default-src 'self'; img-src 'self'; script-src 'self'; style-src 'self'";
        for route in ["/ui", "/ui/", "/ui/index.html"] {
            let response = send_request_bytes(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            let (headers, body) = split_binary_response(&response);
            assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
            assert!(
                headers.contains("Content-Type: text/html; charset=utf-8\r\n"),
                "{headers}"
            );
            assert!(headers.contains(expected_csp), "{headers}");
            assert!(
                headers.contains("X-Content-Type-Options: nosniff\r\n"),
                "{headers}"
            );
            assert!(headers.contains("Connection: close"), "{headers}");
            assert!(
                headers.contains(&format!("Content-Length: {}\r\n", body.len())),
                "{headers}"
            );
            let text = String::from_utf8(body).unwrap();
            assert!(text.contains("/ui/assets/app.js"), "{text}");
            assert!(text.contains("/ui/assets/app.css"), "{text}");
        }

        let response = send_request_bytes(
            address,
            b"GET /ui/assets/app.js HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (headers, body) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(
            headers.contains("Content-Type: text/javascript; charset=utf-8\r\n"),
            "{headers}"
        );
        assert!(headers.contains(expected_csp), "{headers}");
        assert!(
            headers.contains("X-Content-Type-Options: nosniff\r\n"),
            "{headers}"
        );
        assert!(String::from_utf8(body).unwrap().contains("Pharus"));

        let response = send_request_bytes(
            address,
            b"GET /ui/assets/app.css HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (headers, body) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(
            headers.contains("Content-Type: text/css; charset=utf-8\r\n"),
            "{headers}"
        );
        assert!(headers.contains(expected_csp), "{headers}");
        assert!(
            headers.contains("X-Content-Type-Options: nosniff\r\n"),
            "{headers}"
        );
        assert!(String::from_utf8(body).unwrap().contains("--accent"));

        let response = send_request_bytes(
            address,
            b"GET /ui/favicon.svg HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        let (headers, body) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(
            headers.contains("Content-Type: image/svg+xml\r\n"),
            "{headers}"
        );
        assert!(String::from_utf8(body).unwrap().starts_with("<svg"));

        for route in [
            "/ui/assets/missing.js",
            "/ui/unknown",
            "/ui/../Cargo.toml",
            "/ui/assets/../index.html",
            "/ui//assets/app.js",
            "/ui/assets/app.js/",
            "/ui/index.htm",
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "404 Not Found", "not_found");
            assert!(!response.contains("[package]"), "{response}");
            assert!(!response.contains("name = \"pharus\""), "{response}");
        }
        for route in [
            "/ui?x=1",
            "/ui/?x=1",
            "/ui/assets/app.js?limit=1",
            "/ui/favicon.svg?x=1",
            "/ui?x",
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "400 Bad Request", "invalid_query");
        }
        for route in ["/ui", "/ui/assets/app.js", "/ui/favicon.svg"] {
            let response = send_request(
                address,
                format!("POST {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
            assert!(response.contains("Allow: GET\r\n"), "{response}");
        }
        assert!(!missing_root.exists());

        let response = send_request(address, b"GET /cameras HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        let response = send_request(address, b"GET /labels HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");

        fs::remove_file(&path).unwrap();
        let response = send_request_bytes(address, b"GET /ui HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let (headers, _) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        let response = send_request(address, b"GET /cameras HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_error(&response, "500 Internal Server Error", "internal_error");
        server.stop();
    }

    #[test]
    fn disabled_ui_routes_return_404_without_filesystem_or_index_access() {
        let (directory, path) = fixture();
        let missing_root = directory.path().join("missing-output-root");
        let mut api = config_with_ui(false);
        assert!(!api.serve_ui);
        api.bind = "127.0.0.1:0".to_string();
        let server = ApiServer::start(&path, &missing_root, &api).unwrap();
        let address = server.local_addr();
        fs::remove_file(&path).unwrap();

        for route in [
            "/ui",
            "/ui/",
            "/ui/index.html",
            "/ui/assets/app.js",
            "/ui/assets/app.css",
            "/ui/favicon.svg",
            "/ui/unknown",
            "/ui?x=1",
            "/ui/../Cargo.toml",
        ] {
            let response = send_request(
                address,
                format!("GET {route} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            );
            assert_error(&response, "404 Not Found", "not_found");
        }
        let response = send_request(address, b"POST /ui HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        assert!(!missing_root.exists());
        server.stop();
    }

    #[test]
    fn slow_ui_clients_time_out_are_isolated_and_shutdown_promptly() {
        let (directory, path) = fixture();
        let mut api = config_with_ui(true);
        api.request_timeout_ms = 250;
        api.max_connections = 2;
        let server = ApiServer::start(&path, directory.path(), &api).unwrap();
        let address = server.local_addr();
        let metrics = server.metrics();

        let mut slow = TcpStream::connect(address).unwrap();
        slow.write_all(b"GET /ui HTTP/1.1\r\nHost: ").unwrap();
        let started = Instant::now();
        let response = send_request(
            address,
            b"GET /ui/assets/app.js HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a slow UI client delayed another request"
        );

        slow.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut timed_out = String::new();
        slow.read_to_string(&mut timed_out).unwrap();
        assert_error(&timed_out, "408 Request Timeout", "request_timeout");

        let mut slow_shutdown = TcpStream::connect(address).unwrap();
        slow_shutdown
            .write_all(b"GET /ui HTTP/1.1\r\nHost: ")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(metrics.snapshot().active_connections >= 1);
        let started = Instant::now();
        server.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "API shutdown blocked on a slow UI client"
        );
        drop(slow);
        drop(slow_shutdown);
    }
    #[test]
    fn frames_totals_sorting_and_sorted_cursors_are_additive_and_strict() {
        let (directory, path) = fixture();
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let address = server.local_addr();

        let (_, default_body) = get_json(address, "/frames?camera=cam0&limit=1");
        assert!(default_body.get("total").is_none(), "{default_body}");
        assert_eq!(default_body["has_more"], true);
        assert!(default_body["next_cursor"]
            .as_str()
            .unwrap()
            .starts_with("v1."));

        let (_, total_body) = get_json(address, "/frames?camera=cam0&limit=1&include_total=true");
        assert_eq!(total_body["total"], 2);
        assert_eq!(total_body["count"], 1);
        assert_eq!(total_body["frames"][0]["filename"], "frame00000002.jpg");

        let (_, offset_total) = get_json(
            address,
            "/frames?label=person&limit=1&offset=1&include_total=true",
        );
        assert_eq!(offset_total["total"], 2);
        assert_eq!(offset_total["count"], 1);
        assert_eq!(offset_total["frames"][0]["camera_id"], "cam1");

        let (_, oldest) = get_json(address, "/frames?sort=oldest&limit=5&include_total=true");
        assert_eq!(oldest["total"], 4);
        let oldest_ids: Vec<i64> = oldest["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| frame["id"].as_i64().unwrap())
            .collect();
        assert_eq!(oldest_ids, vec![1, 2, 3, 4]);
        assert_eq!(oldest["frames"][0]["filename"], "frame00000001.jpg");
        assert_eq!(oldest["frames"][0]["camera_id"], "cam0");

        let (_, first_oldest_page) = get_json(address, "/frames?sort=oldest&limit=2");
        assert_eq!(first_oldest_page["count"], 2);
        assert_eq!(first_oldest_page["has_more"], true);
        let oldest_cursor = first_oldest_page["next_cursor"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(oldest_cursor.starts_with("v2."), "{oldest_cursor}");
        let (_, second_oldest_page) = get_json(
            address,
            &format!("/frames?sort=oldest&limit=2&cursor={oldest_cursor}"),
        );
        let second_ids: Vec<i64> = second_oldest_page["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| frame["id"].as_i64().unwrap())
            .collect();
        assert_eq!(second_ids, vec![3, 4]);
        assert_eq!(second_oldest_page["has_more"], false);
        assert_eq!(second_oldest_page["next_cursor"], serde_json::Value::Null);

        let newest_cursor = default_body["next_cursor"].as_str().unwrap();
        for route in [
            format!("/frames?cursor={newest_cursor}&sort=oldest"),
            format!("/frames?cursor={oldest_cursor}"),
            "/frames?sort=sideways".to_string(),
            "/frames?sort=".to_string(),
            "/frames?include_total=yes".to_string(),
            "/frames?include_total=".to_string(),
        ] {
            let (headers, body) = get_json(address, &route);
            assert!(
                headers.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{route}: {headers}"
            );
            assert_eq!(body["error"]["code"], "invalid_query", "{route}: {body}");
        }
        server.stop();
    }

    #[test]
    fn frame_context_endpoint_reconstructs_filtered_neighbors_and_is_strict() {
        let (directory, path) = fixture();
        let server = ApiServer::start(&path, directory.path(), &config()).unwrap();
        let address = server.local_addr();

        let (headers, context) = get_json(address, "/frames/3/neighbors");
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
        assert_eq!(context["id"], 3);
        assert_eq!(context["in_result"], true);
        assert_eq!(context["position"], 2);
        assert_eq!(context["total"], 4);
        assert_eq!(context["previous"]["id"], 4);
        assert_eq!(context["previous"]["camera_id"], "cam2");
        assert_eq!(context["next"]["id"], 1);
        assert_eq!(context["next"]["filename"], "frame00000001.jpg");

        let (_, oldest) = get_json(
            address,
            "/frames/1/neighbors?camera=cam0&sort=oldest&from_unix_ns=1700000000000000000",
        );
        assert_eq!(oldest["in_result"], true);
        assert_eq!(oldest["position"], 1);
        assert_eq!(oldest["total"], 2);
        assert_eq!(oldest["previous"], serde_json::Value::Null);
        assert_eq!(oldest["next"]["id"], 3);

        let (_, laste) = get_json(address, "/frames/3/neighbors?camera=cam0&sort=oldest");
        assert_eq!(laste["position"], 2);
        assert_eq!(laste["next"], serde_json::Value::Null);
        assert_eq!(laste["previous"]["id"], 1);

        let (_, excluded) = get_json(address, "/frames/1/neighbors?label=dog");
        assert_eq!(excluded["in_result"], false);
        assert_eq!(excluded["position"], serde_json::Value::Null);
        assert_eq!(excluded["total"], 1);
        assert_eq!(excluded["previous"], serde_json::Value::Null);
        assert_eq!(excluded["next"], serde_json::Value::Null);

        let response = send_request(
            address,
            b"GET /frames/999/neighbors HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "404 Not Found", "not_found");
        let response = send_request(
            address,
            b"GET /frames/abc/neighbors HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "400 Bad Request", "invalid_id");
        let response = send_request(
            address,
            b"POST /frames/1/neighbors HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert_error(&response, "405 Method Not Allowed", "method_not_allowed");
        for route in [
            "/frames/1/neighbors?limit=1",
            "/frames/1/neighbors?offset=0",
            "/frames/1/neighbors?cursor=v1.abc",
            "/frames/1/neighbors?include_total=true",
            "/frames/1/neighbors?sort=sideways",
            "/frames/1/neighbors?from_unix_ns=2&to_unix_ns=1",
            "/frames/1/neighbors?camera=",
        ] {
            let (headers, body) = get_json(address, route);
            assert!(
                headers.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{route}: {headers}"
            );
            assert_eq!(body["error"]["code"], "invalid_query", "{route}: {body}");
        }
        server.stop();
    }

    #[test]
    fn image_routes_support_single_byte_ranges_and_strict_range_validation() {
        let (_directory, path, output_root, first_id, second_id) = create_image_fixture();
        let server =
            ApiServer::start(&path, &output_root, &config_with_serve_images(true)).unwrap();
        let address = server.local_addr();
        let metrics = server.metrics();
        let annotated = fs::read(output_root.join("cam0/frame00000001.jpg")).unwrap();
        let raw = fs::read(output_root.join("cam0/frame00000001_raw.jpg")).unwrap();

        let response = send_request_bytes(
            address,
            format!("GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
        );
        let (headers, body) = split_binary_response(&response);
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
        assert!(headers.contains("Accept-Ranges: bytes\r\n"), "{headers}");
        assert!(
            headers.contains("X-Content-Type-Options: nosniff\r\n"),
            "{headers}"
        );
        assert_eq!(body, annotated);

        let range_cases: [(&str, usize, usize, &str); 4] = [
            ("bytes=0-9", 0, 10, "bytes 0-9/200000"),
            ("bytes=10-13", 10, 14, "bytes 10-13/200000"),
            (
                "bytes=199990-",
                199_990,
                200_000,
                "bytes 199990-199999/200000",
            ),
            ("bytes=-5", 199_995, 200_000, "bytes 199995-199999/200000"),
        ];
        for (range, start, end, content_range) in range_cases {
            let request = format!(
                "GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\nRange: {range}\r\n\r\n"
            );
            let response = send_request_bytes(address, request.as_bytes());
            let (headers, body) = split_binary_response(&response);
            assert!(
                headers.starts_with("HTTP/1.1 206 Partial Content\r\n"),
                "{range}: {headers}"
            );
            assert!(
                headers.contains(&format!("Content-Range: {content_range}\r\n")),
                "{range}: {headers}"
            );
            assert!(
                headers.contains(&format!("Content-Length: {}\r\n", end - start)),
                "{range}: {headers}"
            );
            assert!(headers.contains("Accept-Ranges: bytes\r\n"), "{headers}");
            assert!(
                headers.contains("X-Content-Type-Options: nosniff\r\n"),
                "{headers}"
            );
            assert_eq!(body, annotated[start..end], "{range}");
        }

        let response = send_request_bytes(
            address,
            format!(
                "GET /frames/{first_id}/raw HTTP/1.1\r\nHost: localhost\r\nRange: bytes=2-6\r\n\r\n"
            )
            .as_bytes(),
        );
        let (headers, body) = split_binary_response(&response);
        assert!(
            headers.starts_with("HTTP/1.1 206 Partial Content\r\n"),
            "{headers}"
        );
        assert_eq!(body, raw[2..7]);

        for range in [
            "bytes=200000-",
            "bytes=5-4",
            "bytes=-0",
            "bytes=200000-200001",
        ] {
            let request = format!(
                "GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\nRange: {range}\r\n\r\n"
            );
            let response = send_request_bytes(address, request.as_bytes());
            let (headers, body) = split_binary_response(&response);
            assert!(
                headers.starts_with("HTTP/1.1 416 Range Not Satisfiable\r\n"),
                "{range}: {headers}"
            );
            assert!(
                headers.contains("Content-Range: bytes */200000\r\n"),
                "{range}: {headers}"
            );
            assert!(headers.contains("Content-Type: application/json; charset=utf-8\r\n"));
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["error"]["code"], "range_not_satisfiable", "{body}");
        }
        for range in [
            "items=0-1",
            "bytes=abc",
            "bytes=1-2,3-4",
            "bytes=1",
            "bytes=",
            "",
        ] {
            let request = format!(
                "GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\nRange: {range}\r\n\r\n"
            );
            let response = send_request_bytes(address, request.as_bytes());
            assert_binary_error(&response, "400 Bad Request", "invalid_range");
        }
        let duplicate = format!(
            "GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-1\r\nRange: bytes=2-3\r\n\r\n"
        );
        let response = send_request_bytes(address, duplicate.as_bytes());
        assert_binary_error(&response, "400 Bad Request", "invalid_range");

        let response = send_request_bytes(
            address,
            format!(
                "GET /frames/{second_id}/image?x=1 HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-1\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_binary_error(&response, "400 Bad Request", "invalid_query");
        let response = send_request_bytes(
            address,
            format!(
                "POST /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-1\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_binary_error(&response, "405 Method Not Allowed", "method_not_allowed");

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && metrics.snapshot().active_connections != 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let snapshot = metrics.snapshot();
        assert!(api_request_count(&snapshot, "frame_image", "206") >= 4);
        assert_eq!(api_request_count(&snapshot, "frame_image", "416"), 4);
        assert_eq!(api_request_count(&snapshot, "frame_image", "400"), 8);
        assert!(api_request_count(&snapshot, "frame_raw", "206") >= 1);
        assert!(snapshot.query_errors_total >= 8);

        let disabled_server =
            ApiServer::start(&path, &output_root, &config_with_serve_images(false)).unwrap();
        let response = send_request_bytes(
            disabled_server.local_addr(),
            format!(
                "GET /frames/{first_id}/image HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-1\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_binary_error(&response, "404 Not Found", "not_found");
        disabled_server.stop();
        server.stop();
    }
}
