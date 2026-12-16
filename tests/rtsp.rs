//! RTSP loopback tests on the real videos.
//!
//! The tests need a gst-rtsp-server `test-launch` binary. Set
//! `PHARUS_TEST_LAUNCH`, or install it at
//! `~/.local/lib/pharus-rtsp/test-launch`, `~/.local/bin/test-launch`, or in
//! `PATH`. They skip cleanly when the server, videos, or model are missing.

mod common;

use std::fs;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gstreamer as gst;
use pharus::{
    next_free_index, quote_gst, render_pipeline, resolve_detector, Backend, CameraConfig,
    DetectorConfig, NamingMode, OutputSpec, PipelineConfig, PipelineRunner, ResolvedDetector,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn model_path(name: &str) -> Option<PathBuf> {
    let directory = std::env::var_os("PHARUS_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("models"));
    let path = directory.join(name);
    if path.is_file() {
        Some(path)
    } else {
        if common::require_all() {
            panic!("required test model is not available: {}", path.display());
        }
        None
    }
}

fn video_path(name: &str) -> Option<PathBuf> {
    let directory = std::env::var_os("PHARUS_VIDEO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("videos"));
    let path = directory.join(name);
    if path.is_file() {
        Some(path)
    } else {
        if common::require_all() {
            panic!("required test video is not available: {}", path.display());
        }
        None
    }
}

fn write_labels(path: &Path) {
    let mut file = fs::File::create(path).unwrap();
    for index in 0..80 {
        writeln!(file, "label{index}").unwrap();
    }
}

fn skip_without_nnstreamer() -> bool {
    if pharus::nnstreamer_available() {
        return false;
    }
    common::skip_required("NNStreamer GStreamer elements are not available");
    true
}

fn cpu_detector(model: PathBuf, labels: PathBuf, shared_key: &str) -> ResolvedDetector {
    let config = DetectorConfig {
        backend: Backend::Cpu,
        device: None,
        model,
        labels,
        score_threshold: 0.3,
        shared_key: shared_key.to_string(),
        input_width: Some(300),
        input_height: Some(300),
        decoder_mode: Some("mobilenet-ssd-postprocess".to_string()),
        output_order: Some("0:1:2:3".to_string()),
        output_type: None,
        output_scale: None,
        output_zero_point: None,
        decoder_option3: None,
        gate_score_tensor: None,
        gate: Some(false),
    };
    resolve_detector(&config).unwrap()
}

fn camera(id: &str, uri: &str, width: u32, height: u32) -> CameraConfig {
    CameraConfig {
        id: id.to_string(),
        uri: uri.to_string(),
        detect_fps: 2,
        width,
        height,
        loop_: false,
    }
}

fn jpeg_paths(directory: &Path) -> Vec<PathBuf> {
    let mut frames: Vec<PathBuf> = fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("frame") && name.ends_with(".jpg"))
        })
        .collect();
    frames.sort();
    frames
}

fn first_jpeg(directory: &Path) -> Vec<u8> {
    let frames = jpeg_paths(directory);
    let first = frames
        .first()
        .unwrap_or_else(|| panic!("no JPEG written to {}", directory.display()));
    fs::read(first).unwrap()
}

fn find_test_launch() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("PHARUS_TEST_LAUNCH") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates = vec![manifest_dir().join("target/rtsp-tools/test-launch")];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".local/lib/pharus-rtsp/test-launch"));
        candidates.push(home.join(".local/bin/test-launch"));
    }
    candidates.push(PathBuf::from("/usr/bin/test-launch"));
    candidates.push(PathBuf::from("/usr/local/bin/test-launch"));
    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join("test-launch"))
            .find(|candidate| candidate.is_file())
    })
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct RtspServer {
    child: Child,
    port: u16,
}

impl RtspServer {
    fn start(video: &Path) -> Option<Self> {
        Self::start_on(free_port(), video)
    }

    fn start_on(port: u16, video: &Path) -> Option<Self> {
        let executable = find_test_launch()?;
        let launch = format!(
            "filesrc location={} ! qtdemux ! identity sync=true \
             ! rtph264pay name=pay0 pt=96 config-interval=1",
            quote_gst(&video.to_string_lossy())
        );
        let mut child = Command::new(executable)
            .args(["-p", &port.to_string(), &launch])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let address = format!("127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(status) = child.try_wait() {
                if status.is_some() {
                    return None;
                }
            }
            if TcpStream::connect_timeout(&address.parse().unwrap(), Duration::from_millis(100))
                .is_ok()
            {
                return Some(Self { child, port });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }

    fn uri(&self) -> String {
        format!("rtsp://127.0.0.1:{}/test", self.port)
    }
}

impl Drop for RtspServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn run_for(runners: &[&PipelineRunner], duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        for runner in runners {
            if let Some(pharus::pipeline::PipelineEvent::Error(error)) =
                runner.poll_event(Duration::from_millis(100)).unwrap()
            {
                panic!("pipeline error: {error}");
            }
        }
    }
}

#[test]
fn two_rtsp_pipelines_use_the_real_videos() {
    gst::init().unwrap();
    let Some(first_video) = video_path("crowded_city.mp4") else {
        eprintln!("skipping: videos/crowded_city.mp4 is not available");
        return;
    };
    let Some(second_video) = video_path("pedestrians.mp4") else {
        eprintln!("skipping: videos/pedestrians.mp4 is not available");
        return;
    };
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }
    let Some(first_server) = RtspServer::start(&first_video) else {
        common::skip_required("test-launch is not available");
        return;
    };
    let Some(second_server) = RtspServer::start(&second_video) else {
        common::skip_required("test-launch is not available");
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let detector = Arc::new(cpu_detector(model, labels, "pharus-rtsp-shared"));
    let output_root = directory.path().join("detections");

    let first_camera = camera("crowded", &first_server.uri(), 640, 360);
    let second_camera = camera("pedestrians", &second_server.uri(), 640, 360);
    let first_directory = output_root.join(&first_camera.id);
    let second_directory = output_root.join(&second_camera.id);
    fs::create_dir_all(&first_directory).unwrap();
    fs::create_dir_all(&second_directory).unwrap();
    let output = OutputSpec {
        root: output_root,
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
    let first_runner = PipelineRunner::build(
        &render_pipeline(
            &detector,
            &first_camera,
            &output,
            &PipelineConfig::default(),
        )
        .unwrap(),
    )
    .unwrap();
    let second_runner = PipelineRunner::build(
        &render_pipeline(
            &detector,
            &second_camera,
            &output,
            &PipelineConfig::default(),
        )
        .unwrap(),
    )
    .unwrap();

    first_runner.play().unwrap();
    second_runner.play().unwrap();
    run_for(&[&first_runner, &second_runner], Duration::from_secs(6));
    first_runner.stop();
    second_runner.stop();

    let first_frame = first_jpeg(&first_directory);
    let second_frame = first_jpeg(&second_directory);
    assert_ne!(
        first_frame, second_frame,
        "both RTSP cameras produced the same frame"
    );
}

#[test]
fn rtsp_reconnect_continues_numbering_and_keeps_the_other_camera_running() {
    gst::init().unwrap();
    let Some(first_video) = video_path("crowded_city.mp4") else {
        eprintln!("skipping: videos/crowded_city.mp4 is not available");
        return;
    };
    let Some(second_video) = video_path("town_center_clip.mp4") else {
        eprintln!("skipping: videos/town_center_clip.mp4 is not available");
        return;
    };
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }
    let Some(first_server) = RtspServer::start(&first_video) else {
        common::skip_required("test-launch is not available");
        return;
    };
    let Some(second_server) = RtspServer::start(&second_video) else {
        common::skip_required("test-launch is not available");
        return;
    };
    let first_port = first_server.port;

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let detector = Arc::new(cpu_detector(model, labels, "pharus-rtsp-reconnect"));
    let output_root = directory.path().join("detections");

    let first_camera = camera("crowded", &first_server.uri(), 640, 360);
    let second_camera = camera("town", &second_server.uri(), 640, 360);
    let first_directory = output_root.join(&first_camera.id);
    let second_directory = output_root.join(&second_camera.id);
    fs::create_dir_all(&first_directory).unwrap();
    fs::create_dir_all(&second_directory).unwrap();
    let first_output = OutputSpec {
        root: output_root.clone(),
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
    let second_output = first_output.clone();
    let first_runner = PipelineRunner::build(
        &render_pipeline(
            &detector,
            &first_camera,
            &first_output,
            &PipelineConfig::default(),
        )
        .unwrap(),
    )
    .unwrap();
    let second_runner = PipelineRunner::build(
        &render_pipeline(
            &detector,
            &second_camera,
            &second_output,
            &PipelineConfig::default(),
        )
        .unwrap(),
    )
    .unwrap();

    first_runner.play().unwrap();
    second_runner.play().unwrap();
    run_for(&[&first_runner, &second_runner], Duration::from_secs(4));
    let first_before = next_free_index(&first_directory).unwrap();
    let second_before = next_free_index(&second_directory).unwrap();
    assert!(first_before > 1, "the first RTSP camera wrote no frames");
    assert!(second_before > 1, "the second RTSP camera wrote no frames");

    drop(first_server);
    run_for(&[&second_runner], Duration::from_secs(2));
    first_runner.stop();
    let second_after_outage = next_free_index(&second_directory).unwrap();
    assert!(
        second_after_outage > second_before,
        "the second camera stopped when the first source went away"
    );

    let Some(first_server) = RtspServer::start_on(first_port, &first_video) else {
        second_runner.stop();
        common::skip_required("the RTSP server did not restart");
        return;
    };
    let restarted_output = OutputSpec {
        root: output_root,
        jpeg_quality: 85,
        naming: NamingMode::Counter,
        start_index: first_before,
        display: None,
        max_files: None,
        cooldown_seconds: None,
        metadata: false,
        label_filter: Vec::new(),
        raw_frames: false,
    };
    let restarted_runner = PipelineRunner::build(
        &render_pipeline(
            &detector,
            &first_camera,
            &restarted_output,
            &PipelineConfig::default(),
        )
        .unwrap(),
    )
    .unwrap();
    restarted_runner.play().unwrap();
    run_for(&[&restarted_runner, &second_runner], Duration::from_secs(4));
    restarted_runner.stop();
    second_runner.stop();
    drop(first_server);

    assert!(
        next_free_index(&first_directory).unwrap() > first_before,
        "the restarted RTSP camera wrote no new frames"
    );
    assert!(
        next_free_index(&second_directory).unwrap() > second_after_outage,
        "the unaffected camera stopped writing"
    );
}
