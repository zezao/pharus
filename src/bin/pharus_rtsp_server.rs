use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use serde::Deserialize;

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_BASE_PORT: u16 = 8554;

#[derive(Debug, Default, Deserialize)]
struct ToolConfig {
    #[serde(default)]
    rtsp_server: ServerConfig,
    #[serde(default)]
    cameras: Vec<CameraEntry>,
}

#[derive(Debug, Deserialize)]
struct ServerConfig {
    #[serde(default = "default_host")]
    host: String,
    #[serde(default = "default_base_port")]
    base_port: u16,
    #[serde(default = "default_loop", rename = "loop")]
    loop_: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            base_port: default_base_port(),
            loop_: default_loop(),
        }
    }
}

fn default_host() -> String {
    DEFAULT_HOST.to_string()
}

fn default_base_port() -> u16 {
    DEFAULT_BASE_PORT
}

fn default_loop() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct CameraEntry {
    id: String,
    uri: String,
    #[serde(default, alias = "source")]
    video: Option<PathBuf>,
}

struct Stream {
    id: String,
    uri: String,
    child: Child,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RtspUrl {
    host: String,
    port: u16,
    mount: String,
}

struct Source {
    id: String,
    video: PathBuf,
    uri: String,
    port: u16,
    mount: String,
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path = None;
    let mut write_config = None;
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--write-config" => {
                index += 1;
                let value = arguments
                    .get(index)
                    .context("--write-config needs a path")?;
                write_config = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!(
                    "usage: pharus-rtsp-server [--write-config PATH] <pharus.toml>\n\n\
                     Serves each camera as an RTSP stream. Cameras with an rtsp:// URI\n\
                     are served at that URI when a `video` file is set; file:// cameras\n\
                     are served on [rtsp_server].base_port. Videos loop by default.\n\n\
                     Optional [rtsp_server] keys: host, base_port, loop."
                );
                return Ok(());
            }
            value if !value.starts_with('-') && config_path.is_none() => {
                config_path = Some(PathBuf::from(value));
            }
            other => bail!("unknown argument {other:?}"),
        }
        index += 1;
    }
    let config_path = config_path.context("a Pharus TOML path is required")?;
    let text = fs::read_to_string(&config_path)
        .with_context(|| format!("cannot read {}", config_path.display()))?;
    let config: ToolConfig =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", config_path.display()))?;

    gst::init().context("cannot initialize GStreamer")?;
    let launch = find_test_launch()?;
    let mut sources = Vec::new();
    let mut used_ports = HashMap::new();
    for (camera_index, camera) in config.cameras.iter().enumerate() {
        let Some(source) = resolve_camera(camera, camera_index, &config.rtsp_server, &config_path)?
        else {
            continue;
        };
        if let Some(other) = used_ports.insert(source.port, source.id.clone()) {
            bail!(
                "cameras {} and {} both use RTSP port {}; give each camera a unique port",
                other,
                source.id,
                source.port
            );
        }
        sources.push(source);
    }
    if sources.is_empty() {
        bail!(
            "no RTSP-servable cameras found in {}",
            config_path.display()
        );
    }

    let mut streams = Vec::new();
    for source in sources {
        let pipeline = format!(
            "filesrc location={} ! qtdemux ! identity sync=true \
             ! rtph264pay name=pay0 pt=96 config-interval=1",
            pharus::quote_gst(&source.video.to_string_lossy())
        );
        let mut command = Command::new(&launch);
        command.args(["-p", &source.port.to_string(), "--mount", &source.mount]);
        if config.rtsp_server.loop_ {
            command.arg("--loop");
        }
        let mut child = command
            .arg(&pipeline)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("cannot start {}", launch.display()))?;
        if !wait_for_port(&config.rtsp_server.host, source.port, &mut child) {
            bail!(
                "camera {} did not start an RTSP server on {}:{}",
                source.id,
                config.rtsp_server.host,
                source.port
            );
        }
        let stream = Stream {
            id: source.id,
            uri: source.uri,
            child,
        };
        probe_stream(&stream.uri).with_context(|| {
            format!(
                "camera {} stream source failed to launch at {}",
                stream.id, stream.uri
            )
        })?;
        println!("{:20} {}", stream.id, stream.uri);
        streams.push(stream);
    }

    if let Some(output) = write_config {
        write_rewritten_config(&config_path, &output, &streams)?;
        println!("wrote {} with the RTSP camera URIs", output.display());
    }

    println!("press Ctrl-C to stop the RTSP streams");
    let (signal_tx, signal_rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = signal_tx.send(());
    })
    .context("cannot install the signal handler")?;
    let _ = signal_rx.recv();
    drop(streams);
    Ok(())
}

fn resolve_camera(
    camera: &CameraEntry,
    camera_index: usize,
    server: &ServerConfig,
    config_path: &Path,
) -> Result<Option<Source>> {
    let video = match &camera.video {
        Some(video) => Some(video.clone()),
        None => best_effort_video(&camera.id, config_path, &camera.uri),
    };

    if let Some(url) = parse_rtsp_url(&camera.uri) {
        let video = video.with_context(|| {
            format!(
                "camera {} uses {} but has no `video` file and no videos/{}.mp4 was found",
                camera.id, camera.uri, camera.id
            )
        })?;
        require_video(&camera.id, &video)?;
        let mount = normalize_mount(&url.mount);
        return Ok(Some(Source {
            id: camera.id.clone(),
            video,
            uri: camera.uri.clone(),
            port: url.port,
            mount,
        }));
    }

    let Some(path) = file_uri_path(&camera.uri) else {
        eprintln!(
            "pharus-rtsp-server: skipping camera {} ({})",
            camera.id, camera.uri
        );
        return Ok(None);
    };
    let video = PathBuf::from(path);
    require_video(&camera.id, &video)?;
    let port = server
        .base_port
        .checked_add(camera_index as u16)
        .context("RTSP port range exhausted")?;
    let mount = format!("/{}", camera.id);
    let uri = format!("rtsp://{}:{}{}", server.host, port, mount);
    Ok(Some(Source {
        id: camera.id.clone(),
        video,
        uri,
        port,
        mount,
    }))
}

fn require_video(id: &str, video: &Path) -> Result<()> {
    if !video.is_file() {
        bail!("camera {} video is not a file: {}", id, video.display());
    }
    Ok(())
}

fn normalize_mount(mount: &str) -> String {
    if mount.is_empty() || mount == "/" {
        "/test".to_string()
    } else if mount.starts_with('/') {
        mount.to_string()
    } else {
        format!("/{mount}")
    }
}

fn parse_rtsp_url(uri: &str) -> Option<RtspUrl> {
    let rest = uri.strip_prefix("rtsp://")?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/test".to_string()),
    };
    if authority.is_empty() {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => {
            (host.to_string(), port.parse().ok()?)
        }
        _ => (authority.to_string(), 554),
    };
    if host.is_empty() {
        return None;
    }
    Some(RtspUrl {
        host,
        port,
        mount: path,
    })
}

fn file_uri_path(uri: &str) -> Option<String> {
    let path = uri.strip_prefix("file://")?;
    let path = path
        .strip_prefix("localhost/")
        .map(|value| format!("/{value}"))
        .unwrap_or_else(|| path.to_string());
    Some(percent_decode(&path))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn best_effort_video(id: &str, config_path: &Path, uri: &str) -> Option<PathBuf> {
    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let mut directories = vec![
        config_dir.to_path_buf(),
        config_dir.join("videos"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("videos"),
    ];
    directories.dedup();

    let mut names = vec![
        format!("{id}.mp4"),
        format!("{id}.webm"),
        format!("{id}.mkv"),
    ];
    if let Some(url_name) = uri.rsplit('/').next().filter(|name| !name.is_empty()) {
        names.push(url_name.to_string());
    }
    for directory in directories {
        for name in &names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn probe_stream(uri: &str) -> Result<()> {
    let description = format!(
        "rtspsrc location={} latency=0 ! fakesink sync=false",
        pharus::quote_gst(uri)
    );
    let pipeline =
        gst::parse::launch(&description).context("cannot build the RTSP probe pipeline")?;
    pipeline
        .set_state(gst::State::Playing)
        .context("cannot start the RTSP probe pipeline")?;
    let (result, current, _pending) = pipeline.state(gst::ClockTime::from_seconds(10));
    let _ = pipeline.set_state(gst::State::Null);

    match result {
        Err(_) => bail!("the RTSP client reported an error"),
        Ok(gst::StateChangeSuccess::Async) => bail!("timed out waiting for the RTSP stream"),
        Ok(_) if current == gst::State::Null || current == gst::State::Ready => {
            bail!("the RTSP stream did not reach PAUSED or PLAYING")
        }
        Ok(_) => Ok(()),
    }
}

fn find_test_launch() -> Result<PathBuf> {
    if let Some(value) = std::env::var_os("PHARUS_TEST_LAUNCH") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Ok(path);
        }
        bail!("PHARUS_TEST_LAUNCH is not a file: {}", path.display());
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut candidates = vec![manifest.join("target/rtsp-tools/test-launch")];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/lib/pharus-rtsp/test-launch"));
    }
    candidates.push(PathBuf::from("/usr/bin/test-launch"));
    candidates.push(PathBuf::from("/usr/local/bin/test-launch"));
    if let Some(paths) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&paths)
                .map(|directory| directory.join("test-launch"))
                .collect::<Vec<_>>(),
        );
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!("cannot find test-launch; run scripts/build-rtsp-test-launch or set PHARUS_TEST_LAUNCH")
}

fn wait_for_port(host: &str, port: u16, child: &mut Child) -> bool {
    let address = format!("{host}:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(status) = child.try_wait() {
            if status.is_some() {
                return false;
            }
        }
        if std::net::TcpStream::connect_timeout(
            &address.parse().unwrap(),
            Duration::from_millis(100),
        )
        .is_ok()
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn write_rewritten_config(input: &Path, output: &Path, streams: &[Stream]) -> Result<()> {
    let text = fs::read_to_string(input)?;
    let mut value: toml::Value = toml::from_str(&text)?;
    if let Some(cameras) = value.get_mut("cameras").and_then(toml::Value::as_array_mut) {
        for camera in cameras {
            let Some(table) = camera.as_table_mut() else {
                continue;
            };
            let Some(id) = table.get("id").and_then(toml::Value::as_str) else {
                continue;
            };
            if let Some(stream) = streams.iter().find(|stream| stream.id == id) {
                table.insert("uri".to_string(), toml::Value::String(stream.uri.clone()));
            }
        }
    }
    fs::write(output, toml::to_string_pretty(&value)?)
        .with_context(|| format!("cannot write {}", output.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rtsp_urls() {
        assert_eq!(
            parse_rtsp_url("rtsp://127.0.0.1:8554/crowded"),
            Some(RtspUrl {
                host: "127.0.0.1".to_string(),
                port: 8554,
                mount: "/crowded".to_string(),
            })
        );
        assert_eq!(
            parse_rtsp_url("rtsp://localhost/test"),
            Some(RtspUrl {
                host: "localhost".to_string(),
                port: 554,
                mount: "/test".to_string(),
            })
        );
        assert_eq!(parse_rtsp_url("file:///tmp/video.mp4"), None);
    }

    #[test]
    fn decodes_file_urls() {
        assert_eq!(
            file_uri_path("file:///tmp/a%20clip.mp4"),
            Some("/tmp/a clip.mp4".to_string())
        );
        assert_eq!(
            file_uri_path("file://localhost/tmp/a.mp4"),
            Some("/tmp/a.mp4".to_string())
        );
    }

    #[test]
    fn normalizes_mounts() {
        assert_eq!(normalize_mount("/crowded"), "/crowded");
        assert_eq!(normalize_mount("crowded"), "/crowded");
        assert_eq!(normalize_mount("/"), "/test");
    }
}
