use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::config::ApiConfig;
use crate::index::{FrameQuery, FrameSummary, SqliteIndex};

const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";
const MAX_REQUEST_BYTES: usize = 8192;
const WORKER_IO_TIMEOUT: Duration = Duration::from_millis(100);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
pub const MAX_API_OFFSET: u64 = 1_000_000;

struct ApiState {
    database_path: PathBuf,
    max_connections: usize,
    request_timeout: Duration,
    default_limit: usize,
    max_limit: usize,
}

pub struct ApiServer {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ApiServer {
    pub fn start(index_path: &Path, config: &ApiConfig) -> Result<Self> {
        config.validate().context("invalid API configuration")?;
        let bind = config.bind_addr()?;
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
        let state = Arc::new(ApiState {
            database_path: index_path.to_path_buf(),
            max_connections: config.max_connections,
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            default_limit: config.default_limit,
            max_limit: config.max_limit,
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let active = Arc::new(AtomicUsize::new(0));
        let handle = thread::Builder::new()
            .name("pharus-api".to_string())
            .spawn(move || serve_api(listener, state, thread_shutdown, active))
            .context("cannot spawn the API listener thread")?;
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

impl Drop for ApiServer {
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

fn serve_api(
    listener: TcpListener,
    state: Arc<ApiState>,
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
                if active.load(Ordering::Relaxed) >= state.max_connections {
                    drop(stream);
                    continue;
                }
                active.fetch_add(1, Ordering::Relaxed);
                let state = Arc::clone(&state);
                let shutdown = Arc::clone(&shutdown);
                let active_for_worker = Arc::clone(&active);
                match thread::Builder::new()
                    .name("pharus-api-conn".to_string())
                    .spawn(move || {
                        let _guard = ActiveGuard(active_for_worker);
                        handle_connection(stream, &state, &shutdown);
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

fn handle_connection(mut stream: TcpStream, state: &ApiState, shutdown: &AtomicBool) {
    let io_timeout = WORKER_IO_TIMEOUT.min(state.request_timeout);
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_nodelay(true);
    let deadline = Instant::now() + state.request_timeout;
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if shutdown.load(Ordering::Relaxed) {
            return;
        }
        if Instant::now() >= deadline {
            let _ = send_error(
                &mut stream,
                "408 Request Timeout",
                "",
                "request_timeout",
                "request timed out",
                shutdown,
                state.request_timeout,
            );
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_REQUEST_BYTES {
                    let _ = send_error(
                        &mut stream,
                        "431 Request Header Fields Too Large",
                        "",
                        "request_too_large",
                        "request headers too large",
                        shutdown,
                        state.request_timeout,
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
        let _ = send_error(
            &mut stream,
            "400 Bad Request",
            "",
            "bad_request",
            "incomplete request",
            shutdown,
            state.request_timeout,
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
        let _ = send_error(
            &mut stream,
            "400 Bad Request",
            "",
            "bad_request",
            "malformed request line",
            shutdown,
            state.request_timeout,
        );
        return;
    }
    let method = method.unwrap_or_default();
    let target = target.unwrap_or_default();
    if method != "GET" {
        let _ = send_error(
            &mut stream,
            "405 Method Not Allowed",
            "Allow: GET\r\n",
            "method_not_allowed",
            "only GET is supported",
            shutdown,
            state.request_timeout,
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
            );
            return;
        }
    };
    let _ = handle_get(&mut stream, state, shutdown, path, query);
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
            );
        }
        return respond_health(stream, state, shutdown);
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
                );
            }
        };
        return respond_frames(stream, state, shutdown, &filter);
    }

    if let Some(id_value) = path.strip_prefix("/frames/") {
        if id_value.is_empty() || id_value.contains('/') {
            return send_error(
                stream,
                "404 Not Found",
                "",
                "not_found",
                "route not found",
                shutdown,
                state.request_timeout,
            );
        }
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
            );
        }
        return respond_frame_detail(stream, state, shutdown, id);
    }

    send_error(
        stream,
        "404 Not Found",
        "",
        "not_found",
        "route not found",
        shutdown,
        state.request_timeout,
    )
}

fn respond_health(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout);
    };
    let frames = match index.frame_count() {
        Ok(frames) => frames,
        Err(error) => {
            eprintln!(
                "pharus: api: cannot count frames in {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout);
        }
    };
    let detections = match index.detection_count() {
        Ok(detections) => detections,
        Err(error) => {
            eprintln!(
                "pharus: api: cannot count detections in {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout);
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
    )
}

fn respond_frames(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    filter: &FrameQuery,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout);
    };
    let page = match index.query_frames(filter) {
        Ok(page) => page,
        Err(error) => {
            eprintln!(
                "pharus: api: frame query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout);
        }
    };
    let response = FrameListResponse {
        frames: &page.frames,
        limit: filter.limit,
        offset: filter.offset,
        count: page.frames.len(),
        has_more: page.has_more,
    };
    send_json(
        stream,
        "200 OK",
        "",
        &response,
        shutdown,
        state.request_timeout,
    )
}

fn respond_frame_detail(
    stream: &mut TcpStream,
    state: &ApiState,
    shutdown: &AtomicBool,
    id: i64,
) -> io::Result<()> {
    let Some(index) = open_reader(state) else {
        return send_internal_error(stream, shutdown, state.request_timeout);
    };
    let detail = match index.frame_detail(id) {
        Ok(detail) => detail,
        Err(error) => {
            eprintln!(
                "pharus: api: frame detail query failed for {}: {error:#}",
                state.database_path.display()
            );
            return send_internal_error(stream, shutdown, state.request_timeout);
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
        );
    };
    send_json(
        stream,
        "200 OK",
        "",
        &detail,
        shutdown,
        state.request_timeout,
    )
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
) -> io::Result<()> {
    send_error(
        stream,
        "500 Internal Server Error",
        "",
        "internal_error",
        "internal API error",
        shutdown,
        timeout,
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

fn parse_frames_query(
    pairs: &[(String, String)],
    state: &ApiState,
) -> std::result::Result<FrameQuery, String> {
    let mut camera_id = None;
    let mut label = None;
    let mut from_unix_ns = None;
    let mut to_unix_ns = None;
    let mut limit = state.default_limit;
    let mut offset = 0;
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
                offset = parsed;
            }
            other => return Err(format!("unknown query parameter {other:?}")),
        }
    }
    if let (Some(from), Some(to)) = (from_unix_ns, to_unix_ns) {
        if from > to {
            return Err("from_unix_ns must not exceed to_unix_ns".to_string());
        }
    }
    Ok(FrameQuery {
        camera_id,
        label,
        from_unix_ns,
        to_unix_ns,
        limit,
        offset,
    })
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

fn send_json<T: Serialize>(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &str,
    body: &T,
    shutdown: &AtomicBool,
    timeout: Duration,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(body).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("cannot serialize API response: {error}"),
        )
    })?;
    send_response(stream, status, extra_headers, &bytes, shutdown, timeout)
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
) -> io::Result<()> {
    let body = ErrorResponse {
        error: ErrorBody { code, message },
    };
    send_json(stream, status, extra_headers, &body, shutdown, timeout)
}

fn send_response(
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
    let mut written = 0usize;
    while written < response.len() {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "api response interrupted",
            ));
        }
        match stream.write(&response[written..]) {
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
    let _ = stream.flush();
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
        let (_directory, path) = fixture();
        let server = ApiServer::start(&path, &config()).unwrap();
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
        let (_directory, path) = fixture();
        let server = ApiServer::start(&path, &config()).unwrap();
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
        let (_directory, path) = fixture();
        let mut api = config();
        api.request_timeout_ms = 2000;
        let server = ApiServer::start(&path, &api).unwrap();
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
        let (_directory, path) = fixture();
        let mut api = config();
        api.max_connections = 1;
        api.request_timeout_ms = 250;
        let server = ApiServer::start(&path, &api).unwrap();
        let address = server.local_addr();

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
        server.stop();
    }

    #[test]
    fn bind_failure_and_unusable_indexes_fail_clearly_without_creating_a_database() {
        let (_directory, path) = fixture();
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = occupied.local_addr().unwrap();
        let mut api = config();
        api.bind = address.to_string();
        let error = match ApiServer::start(&path, &api) {
            Ok(_) => panic!("API listener bound an already occupied address"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(message.contains("cannot bind API listener"), "{message}");
        assert!(message.contains(&address.to_string()), "{message}");

        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.sqlite3");
        let error = match ApiServer::start(&missing, &config()) {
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
        assert!(ApiServer::start(directory.path(), &config()).is_err());
    }

    #[test]
    fn api_queries_tolerate_a_concurrent_wal_writer_without_blocking_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("concurrent.sqlite3");
        let service = IndexService::start(&path).unwrap();
        let handle = service.handle();
        let server = ApiServer::start(&path, &config()).unwrap();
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
}
