mod common;

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSrc;
use pharus::{
    metadata_sidecar_path, parse_frame_name, parse_raw_frame_name, parse_timestamped_frame_name,
    quote_gst, spawn_camera_with_options, BoxMetadata, CameraConfig, CameraRuntimeOptions,
    CameraState, Config, DaemonEvent, Detection, EventConsumer, IndexedFrame, MetadataCollector,
    NormalizedBox, ObjectTracker, PipelineConfig, PipelineRunner, ResolvedDetector, SqliteIndex,
    TensorType, TrackEndReason, TrackEventKind, TrackState, TrackingConfig,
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

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn has_jpeg(directory: &Path) -> bool {
    fs::read_dir(directory)
        .map(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| parse_frame_name(name).is_some())
            })
        })
        .unwrap_or(false)
}

#[test]
fn sigint_stops_the_daemon_after_flushing_frames() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }
    let Some(video) = video_path("crowded_city.mp4") else {
        eprintln!("skipping: videos/crowded_city.mp4 is not available");
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let output_root = directory.path().join("detections");
    let config = directory.path().join("pharus.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-sigint"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[supervision]
stall_timeout_seconds = 15

[[cameras]]
id = "crowded"
uri = "file://{}"
detect_fps = 2
width = 640
height = 360
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let camera_directory = output_root.join("crowded");
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !has_jpeg(&camera_directory) {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("pharus exited before writing a frame: {status}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(has_jpeg(&camera_directory), "pharus wrote no frames");

    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    assert!(status.success(), "pharus failed on SIGINT: {status}");
    assert!(
        has_jpeg(&camera_directory),
        "the last frame was not flushed"
    );
    let sidecars = fs::read_dir(&camera_directory)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".json"))
        })
        .count();
    assert_eq!(sidecars, 0, "metadata sidecars were written by default");
}

#[test]
fn an_unknown_label_filter_fails_fast() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let config = directory.path().join("pharus.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-unknown-label"
gate = false

[output]
root = "{}"
jpeg_quality = 85
label_filter = ["not_a_label"]

[[cameras]]
id = "unknown"
uri = "file:///does/not/matter.mp4"
detect_fps = 2
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            directory.path().join("detections").display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .expect("pharus did not fail fast on an unknown label filter");
    assert!(!status.success(), "pharus accepted an unknown label filter");
}

#[test]
fn an_unloadable_model_fails_fast() {
    if skip_without_nnstreamer() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let model = directory.path().join("broken.tflite");
    fs::write(&model, b"not a tflite model").unwrap();
    let config = directory.path().join("pharus.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-broken"
input_width = 300
input_height = 300
decoder_mode = "mobilenet-ssd-postprocess"
output_order = "0:1:2:3"
output_type = "float32"

[output]
root = "{}"
jpeg_quality = 85

[[cameras]]
id = "broken"
uri = "file:///does/not/matter.mp4"
detect_fps = 2
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            directory.path().join("detections").display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .expect("pharus did not fail fast on an unloadable model");
    assert!(!status.success(), "pharus accepted an unloadable model");
}

fn write_frame(directory: &Path, number: u64) -> PathBuf {
    fs::create_dir_all(directory).unwrap();
    let path = directory.join(format!("frame{number:08}.jpg"));
    fs::write(&path, b"x").unwrap();
    path
}

fn write_frame_sidecar(frame: &Path) -> PathBuf {
    let sidecar = metadata_sidecar_path(frame);
    fs::write(&sidecar, b"{}").unwrap();
    sidecar
}

fn managed_jpegs(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("frame") && name.ends_with(".jpg"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn managed_sidecars(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("frame") && name.ends_with(".json"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn disk_limits_prune_old_frames_across_restarts() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }
    let Some(video) = video_path("crowded_city.mp4") else {
        eprintln!("skipping: videos/crowded_city.mp4 is not available");
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("crowded");
    for number in 1..=10 {
        let frame = write_frame(&camera_directory, number);
        write_frame_sidecar(&frame);
    }
    let expired = write_frame(&camera_directory, 100);
    let expired_sidecar = write_frame_sidecar(&expired);
    let file = fs::OpenOptions::new().write(true).open(&expired).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60))
        .unwrap();
    let unrelated_json = camera_directory.join("notes.json");
    fs::write(&unrelated_json, b"keep").unwrap();

    let config = directory.path().join("pharus.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-disk-limits"
gate = false

[output]
root = "{}"
jpeg_quality = 85
metadata = true
max_files_per_camera = 5
retention_days = 7

[[cameras]]
id = "crowded"
uri = "file://{}"
detect_fps = 2
width = 640
height = 360
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline
        && (expired.exists() || pharus::next_free_index(&camera_directory).unwrap() <= 11)
    {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("pharus exited before writing a frame: {status}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!expired.exists(), "the expired frame was not removed");
    assert!(
        pharus::next_free_index(&camera_directory).unwrap() > 11,
        "pharus wrote no new frames"
    );

    let frame_count = || {
        fs::read_dir(&camera_directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("frame") && name.ends_with(".jpg"))
            })
            .count()
    };
    let cap_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < cap_deadline && frame_count() > 5 {
        std::thread::sleep(Duration::from_millis(100));
    }

    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    assert!(status.success(), "pharus failed on SIGINT: {status}");

    assert!(!expired.exists(), "the expired frame was not removed");
    assert!(
        !expired_sidecar.exists(),
        "the expired frame sidecar was not removed"
    );
    assert!(
        unrelated_json.exists(),
        "an unrelated JSON file was removed"
    );
    let frames = frame_count();
    assert!(frames <= 5, "the per-camera cap left {frames} frames");
    let jpegs = managed_jpegs(&camera_directory);
    let sidecars = managed_sidecars(&camera_directory);
    assert_eq!(
        sidecars.len(),
        jpegs.len(),
        "kept frames and sidecars do not match: frames={jpegs:?} sidecars={sidecars:?}"
    );
    for jpeg in &jpegs {
        let stem = jpeg.strip_suffix(".jpg").unwrap();
        assert!(
            camera_directory.join(format!("{stem}.json")).exists(),
            "the kept frame {jpeg} has no sidecar"
        );
    }
}

fn make_pattern_video(path: &Path, pattern: &str) {
    make_pattern_video_with_buffers(path, pattern, 5);
}

fn make_pattern_video_with_buffers(path: &Path, pattern: &str, buffers: u64) {
    gst::init().unwrap();
    let description = format!(
        "videotestsrc num-buffers={buffers} pattern={pattern} \
         ! video/x-raw,width=320,height=240,framerate=5/1 \
         ! vp8enc deadline=1 ! webmmux ! filesink location={}",
        quote_gst(&path.to_string_lossy())
    );
    let runner = PipelineRunner::build(&description).unwrap();
    runner.play().unwrap();
    runner.wait_for_eos(Duration::from_secs(30)).unwrap();
    runner.stop();
}

fn make_moving_video(path: &Path, buffers: u64) {
    gst::init().unwrap();
    let description = format!(
        "videotestsrc num-buffers={buffers} pattern=smpte horizontal-speed=8 \
         ! video/x-raw,width=320,height=240,framerate=5/1 \
         ! vp8enc deadline=1 ! webmmux ! filesink location={}",
        quote_gst(&path.to_string_lossy())
    );
    let runner = PipelineRunner::build(&description).unwrap();
    runner.play().unwrap();
    runner.wait_for_eos(Duration::from_secs(30)).unwrap();
    runner.stop();
}

fn make_short_video(path: &Path) {
    make_pattern_video(path, "smpte100");
}

fn write_motion_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    database: &Path,
    camera_id: &str,
) {
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-motion-test"
gate = false

[output]
root = "{}"
jpeg_quality = 85
metadata = true

[index]
enabled = true
path = "{}"

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[motion]
enabled = true
analysis_width = 32
analysis_height = 24
pixel_threshold = 10
min_changed_ratio = 0.001
hold_seconds = 0.0
evaluation_interval_ms = 0

[[cameras]]
id = "{}"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            database.display(),
            camera_id,
            video.display()
        ),
    )
    .unwrap();
}

#[test]
fn motion_gating_skips_static_clips_and_runs_moving_clips() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let static_video = directory.path().join("static.webm");
    let moving_video = directory.path().join("moving.webm");
    make_pattern_video(&static_video, "black");
    make_moving_video(&moving_video, 5);

    let static_root = directory.path().join("static-detections");
    let static_database = directory.path().join("static.sqlite3");
    let static_config = directory.path().join("static.toml");
    write_motion_config(
        &static_config,
        &model,
        &labels,
        &static_root,
        &static_video,
        &static_database,
        "static",
    );
    let static_stderr = run_daemon_capture_stderr(&static_config);
    let static_directory = static_root.join("static");
    assert!(
        managed_jpegs(&static_directory).is_empty(),
        "the static clip wrote detector frames"
    );
    assert!(
        managed_sidecars(&static_directory).is_empty(),
        "the static clip wrote metadata sidecars"
    );
    let static_stats = stats_lines(&static_stderr, "static");
    let static_line = static_stats.last().expect("no static stats log line");
    assert_eq!(stats_field(static_line, "saved"), "0", "{static_line}");
    assert!(
        stats_field(static_line, "motion_evaluated")
            .parse::<u64>()
            .unwrap()
            > 0,
        "{static_line}"
    );
    assert_eq!(
        stats_field(static_line, "motion_triggered"),
        "0",
        "{static_line}"
    );
    assert_eq!(
        stats_field(static_line, "latency_ms"),
        "n/a",
        "the static clip invoked tensor_filter: {static_line}"
    );
    assert!(
        stats_field(static_line, "motion_skipped")
            .parse::<u64>()
            .unwrap()
            > 0,
        "{static_line}"
    );
    let static_index = SqliteIndex::open(&static_database).unwrap();
    assert!(
        static_index.frames().unwrap().is_empty(),
        "the static clip indexed detector frames"
    );
    drop(static_index);

    let moving_root = directory.path().join("moving-detections");
    let moving_database = directory.path().join("moving.sqlite3");
    let moving_config = directory.path().join("moving.toml");
    write_motion_config(
        &moving_config,
        &model,
        &labels,
        &moving_root,
        &moving_video,
        &moving_database,
        "moving",
    );
    let moving_stderr = run_daemon_capture_stderr(&moving_config);
    let moving_directory = moving_root.join("moving");
    let jpegs = managed_jpegs(&moving_directory);
    assert!(
        !jpegs.is_empty(),
        "the moving clip did not save detector frames: {moving_stderr}"
    );
    let sidecars = managed_sidecars(&moving_directory);
    assert_eq!(
        sidecars.len(),
        jpegs.len(),
        "moving clip frames and sidecars differ: {jpegs:?} {sidecars:?}"
    );
    let moving_stats = stats_lines(&moving_stderr, "moving");
    let moving_line = moving_stats.last().expect("no moving stats log line");
    assert_eq!(
        stats_field(moving_line, "saved").parse::<u64>().unwrap(),
        jpegs.len() as u64,
        "{moving_line}"
    );
    assert!(
        stats_field(moving_line, "motion_evaluated")
            .parse::<u64>()
            .unwrap()
            > 0,
        "{moving_line}"
    );
    assert!(
        stats_field(moving_line, "motion_triggered")
            .parse::<u64>()
            .unwrap()
            > 0,
        "{moving_line}"
    );
    let moving_index = SqliteIndex::open(&moving_database).unwrap();
    let frames = moving_index.frames().unwrap();
    assert_eq!(frames.len(), jpegs.len());
    assert_eq!(frames[0].camera_id, "moving");
}

#[test]
fn motion_gating_does_not_emit_saved_frame_events_for_a_static_clip() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("static-events.webm");
    make_pattern_video(&video, "black");
    let output_root = directory.path().join("detections");
    let config_path = directory.path().join("static-events.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-motion-events"
gate = false

[output]
root = "{}"
jpeg_quality = 85
metadata = true

[motion]
enabled = true
analysis_width = 32
analysis_height = 24
pixel_threshold = 10
min_changed_ratio = 0.001
hold_seconds = 0.0
evaluation_interval_ms = 0

[[cameras]]
id = "static"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    let detector = Arc::new(pharus::resolve_detector(&config.detector).unwrap());
    let (publisher, receiver) = pharus::event_channel(256);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_consumer = Arc::clone(&seen);
    let consumer = EventConsumer::spawn(receiver, move |event| {
        seen_consumer.lock().unwrap().push(event);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = spawn_camera_with_options(
        config.cameras[0].clone(),
        detector,
        config.output.clone(),
        PipelineConfig::default(),
        Duration::from_secs(15),
        Arc::clone(&shutdown),
        CameraRuntimeOptions {
            stats_interval: Some(Duration::from_secs(60)),
            events: Some(publisher),
            metrics_enabled: false,
            motion: config.motion.clone(),
            tracking: Default::default(),
        },
    );
    task.handle.join().unwrap();
    consumer.stop();
    let events = seen.lock().unwrap().clone();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DaemonEvent::FrameSaved { .. })),
        "the static motion-gated clip emitted FrameSaved: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::StatsSummary { stats, final_update: true, .. }
                if stats.saved == 0
                    && stats.motion.is_some_and(|motion| {
                        motion.triggered == 0 && motion.skipped > 0
                    })
        )),
        "no final motion stats summary: {events:?}"
    );
    assert!(managed_jpegs(&output_root.join("static")).is_empty());
}

fn synthetic_ssd_detector(directory: &Path) -> ResolvedDetector {
    let labels = directory.join("synthetic-labels.txt");
    fs::write(&labels, "person\ncar\n").unwrap();
    let model = directory.join("synthetic-model.tflite");
    fs::write(&model, b"model").unwrap();
    ResolvedDetector {
        framework: "tensorflow-lite".to_string(),
        custom: None,
        model,
        labels,
        shared_key: "pharus-synthetic-tracker".to_string(),
        input_width: 300,
        input_height: 300,
        decoder_mode: "mobilenet-ssd-postprocess".to_string(),
        output_order: Some([0, 1, 2, 3]),
        output_tensors: 4,
        output_type: TensorType::Float32,
        dequantization: None,
        gate: false,
        gate_score_tensor: None,
        score_threshold: 0.5,
        decoder_option3: "0:1:2:3,50".to_string(),
    }
}

fn push_ssd_frame(source: &AppSrc, pts_ns: u64, detections: &[(u32, f32, [f32; 4])]) {
    let mut locations = Vec::with_capacity(detections.len() * 4);
    let mut classes = Vec::with_capacity(detections.len());
    let mut scores = Vec::with_capacity(detections.len());
    for &(class_id, score, [ymin, xmin, ymax, xmax]) in detections {
        locations.extend_from_slice(&[ymin, xmin, ymax, xmax]);
        classes.push(class_id as f32);
        scores.push(score);
    }
    let counts = vec![detections.len() as f32];
    let mut buffer = gst::Buffer::new();
    {
        let buffer_ref = buffer.get_mut().unwrap();
        for values in [locations, classes, scores, counts] {
            let mut bytes = Vec::with_capacity(values.len() * 4);
            for value in values {
                bytes.extend_from_slice(&value.to_ne_bytes());
            }
            buffer_ref.append_memory(gst::Memory::from_slice(bytes));
        }
        buffer_ref.set_pts(gst::ClockTime::from_nseconds(pts_ns));
    }
    source.push_buffer(buffer).unwrap();
}

fn drain_collector_frames(collector: &mut MetadataCollector, expected: u64) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        collector.drain_available();
        if collector.totals().frames >= expected || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        collector.totals().frames,
        expected,
        "synthetic detection frame was not decoded"
    );
}

fn track_events_from(events: Vec<DaemonEvent>) -> Vec<pharus::TrackEvent> {
    events
        .into_iter()
        .filter_map(|event| match event {
            DaemonEvent::TrackLifecycle { camera_id, event } if camera_id == "synthetic" => {
                Some(event)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn tracking_collector_emits_ordered_lifecycle_events_and_ignores_detection_gaps() {
    gst::init().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let detector = synthetic_ssd_detector(directory.path());
    let camera = CameraConfig {
        id: "synthetic".to_string(),
        uri: "file:///tmp/synthetic".to_string(),
        detect_fps: 5,
        width: 640,
        height: 360,
        loop_: false,
    };
    let description = "appsrc name=track_source format=time \
         caps=\"other/tensors,format=static,num-tensors=4,\
         types=\\\"float32,float32,float32,float32\\\"\" \
         ! appsink name=metadata_sink sync=false async=false emit-signals=false \
           max-buffers=16 drop=true";
    let runner = PipelineRunner::build(description).unwrap();
    let mut collector = MetadataCollector::new(&runner, &detector, &camera).unwrap();
    let tracker = ObjectTracker::new(TrackingConfig {
        enabled: true,
        iou_threshold: 0.3,
        max_age: 1,
        min_hits: 2,
        max_tracks: 8,
    })
    .unwrap();
    let (publisher, receiver) = pharus::event_channel(64);
    collector.attach_tracking(tracker, Some(publisher));
    runner.play().unwrap();
    let source = runner
        .pipeline()
        .by_name("track_source")
        .unwrap()
        .downcast::<AppSrc>()
        .unwrap();

    push_ssd_frame(&source, 0, &[(0, 0.8, [0.1, 0.1, 0.3, 0.3])]);
    drain_collector_frames(&mut collector, 1);
    let first = track_events_from(receiver.drain());
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].track_id, 1);
    assert_eq!(first[0].kind, TrackEventKind::Started);
    assert_eq!(first[0].state, TrackState::Tentative);

    push_ssd_frame(&source, 100_000_000, &[(0, 0.9, [0.1, 0.12, 0.3, 0.32])]);
    drain_collector_frames(&mut collector, 2);
    let second = track_events_from(receiver.drain());
    assert_eq!(
        second.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Updated, TrackEventKind::Confirmed]
    );
    assert!(second.iter().all(|event| event.track_id == 1));

    push_ssd_frame(
        &source,
        60_000_000_000,
        &[(0, 0.85, [0.1, 0.14, 0.3, 0.34])],
    );
    drain_collector_frames(&mut collector, 3);
    let after_gap = track_events_from(receiver.drain());
    assert_eq!(
        after_gap.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Updated]
    );
    assert_eq!(after_gap[0].track_id, 1);
    assert_eq!(after_gap[0].state, TrackState::Confirmed);
    assert_eq!(collector.tracking_totals().unwrap().active, 1);

    push_ssd_frame(&source, 60_100_000_000, &[]);
    drain_collector_frames(&mut collector, 4);
    let lost = track_events_from(receiver.drain());
    assert_eq!(
        lost.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Lost]
    );
    assert_eq!(lost[0].state, TrackState::Lost);

    push_ssd_frame(&source, 60_200_000_000, &[]);
    drain_collector_frames(&mut collector, 5);
    let timed_out = track_events_from(receiver.drain());
    assert_eq!(
        timed_out.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Ended]
    );
    assert_eq!(timed_out[0].reason, Some(TrackEndReason::Timeout));
    assert_eq!(collector.tracking_totals().unwrap().active, 0);

    push_ssd_frame(&source, 0, &[(1, 0.9, [0.5, 0.5, 0.7, 0.7])]);
    drain_collector_frames(&mut collector, 6);
    let restarted = track_events_from(receiver.drain());
    assert_eq!(
        restarted.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Started]
    );
    assert_eq!(restarted[0].track_id, 2);

    push_ssd_frame(&source, 100_000_000, &[(1, 0.9, [0.5, 0.52, 0.7, 0.72])]);
    drain_collector_frames(&mut collector, 7);
    let confirmed = track_events_from(receiver.drain());
    assert_eq!(
        confirmed.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Updated, TrackEventKind::Confirmed]
    );
    collector.finish_tracking(TrackEndReason::Stopped);
    let stopped = track_events_from(receiver.drain());
    assert_eq!(
        stopped.iter().map(|event| event.kind).collect::<Vec<_>>(),
        vec![TrackEventKind::Ended]
    );
    assert_eq!(stopped[0].track_id, 2);
    assert_eq!(stopped[0].reason, Some(TrackEndReason::Stopped));

    push_ssd_frame(&source, 0, &[(0, 0.9, [0.1, 0.1, 0.3, 0.3])]);
    drain_collector_frames(&mut collector, 8);
    let after_stop = track_events_from(receiver.drain());
    assert_eq!(after_stop[0].track_id, 3);
    assert_eq!(after_stop[0].kind, TrackEventKind::Started);
    collector.finish_tracking(TrackEndReason::Reset);
    let reset = track_events_from(receiver.drain());
    assert_eq!(reset[0].track_id, 3);
    assert_eq!(reset[0].kind, TrackEventKind::Ended);
    assert_eq!(reset[0].reason, Some(TrackEndReason::Reset));

    assert_eq!(
        collector.tracking_totals().unwrap(),
        pharus::TrackingTotals {
            active: 0,
            started: 3,
            ended: 3,
            dropped: 0,
        }
    );
    runner.stop();
}

#[test]
fn tracking_disabled_emits_no_track_events_and_keeps_existing_summary() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("disabled-tracking.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config_path = directory.path().join("disabled-tracking.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-tracking-disabled"
gate = false

[output]
root = "{}"
jpeg_quality = 85
metadata = true

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[[cameras]]
id = "disabled"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    assert!(!config.tracking.enabled);
    let detector = Arc::new(pharus::resolve_detector(&config.detector).unwrap());
    let (publisher, receiver) = pharus::event_channel(256);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_consumer = Arc::clone(&seen);
    let consumer = EventConsumer::spawn(receiver, move |event| {
        seen_consumer.lock().unwrap().push(event);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = spawn_camera_with_options(
        config.cameras[0].clone(),
        detector,
        config.output.clone(),
        PipelineConfig::default(),
        Duration::from_secs(15),
        Arc::clone(&shutdown),
        CameraRuntimeOptions {
            stats_interval: Some(Duration::from_secs(60)),
            events: Some(publisher),
            metrics_enabled: false,
            motion: config.motion.clone(),
            tracking: config.tracking.clone(),
        },
    );
    task.handle.join().unwrap();
    consumer.stop();
    let events = seen.lock().unwrap().clone();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DaemonEvent::TrackLifecycle { .. })),
        "tracking disabled emitted track events: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::StatsSummary { stats, final_update: true, .. }
                if stats.tracking.is_none()
        )),
        "tracking disabled changed the stats summary: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DaemonEvent::FrameSaved { .. })),
        "tracking disabled changed saved-frame events: {events:?}"
    );
    assert!(!managed_jpegs(&output_root.join("disabled")).is_empty());
}

#[test]
fn tracking_enabled_camera_emits_ordered_lifecycle_events_and_stats() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("tracking.webm");
    make_moving_video(&video, 20);
    let output_root = directory.path().join("detections");
    let config_path = directory.path().join("tracking.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-tracking-camera"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[tracking]
enabled = true
iou_threshold = 0.25
max_age = 1
min_hits = 2
max_tracks = 16

[[cameras]]
id = "tracked"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    assert!(config.tracking.enabled);
    let detector = Arc::new(pharus::resolve_detector(&config.detector).unwrap());
    let (publisher, receiver) = pharus::event_channel(512);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_consumer = Arc::clone(&seen);
    let consumer = EventConsumer::spawn(receiver, move |event| {
        seen_consumer.lock().unwrap().push(event);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = spawn_camera_with_options(
        config.cameras[0].clone(),
        detector,
        config.output.clone(),
        PipelineConfig::default(),
        Duration::from_secs(15),
        Arc::clone(&shutdown),
        CameraRuntimeOptions {
            stats_interval: Some(Duration::from_secs(60)),
            events: Some(publisher),
            metrics_enabled: false,
            motion: config.motion.clone(),
            tracking: config.tracking.clone(),
        },
    );
    task.handle.join().unwrap();
    consumer.stop();
    let events = seen.lock().unwrap().clone();

    let mut started_ids = HashSet::new();
    let mut ended_ids = HashSet::new();
    let mut max_id = 0u64;
    let mut had_confirmed = false;
    let mut track_event_count = 0usize;
    for event in &events {
        let DaemonEvent::TrackLifecycle { camera_id, event } = event else {
            continue;
        };
        if camera_id != "tracked" {
            continue;
        }
        track_event_count += 1;
        if started_ids.insert(event.track_id) {
            assert_eq!(
                event.kind,
                TrackEventKind::Started,
                "track {event:?} did not start on its first event"
            );
            assert!(
                event.track_id > max_id,
                "track ids were not monotonic: {event:?}"
            );
            max_id = event.track_id;
        } else {
            assert!(
                !ended_ids.contains(&event.track_id),
                "track emitted an event after ending: {event:?}"
            );
        }
        match event.kind {
            TrackEventKind::Started => assert_eq!(event.state, TrackState::Tentative),
            TrackEventKind::Updated => {}
            TrackEventKind::Confirmed => {
                had_confirmed = true;
                assert_eq!(event.state, TrackState::Confirmed);
            }
            TrackEventKind::Lost => assert_eq!(event.state, TrackState::Lost),
            TrackEventKind::Ended => {
                assert_eq!(event.state, TrackState::Ended);
                assert!(ended_ids.insert(event.track_id));
            }
        }
    }
    assert!(
        track_event_count > 0,
        "tracking emitted no lifecycle events: {events:?}"
    );
    assert!(had_confirmed, "no track was confirmed: {events:?}");
    assert_eq!(
        started_ids, ended_ids,
        "started tracks were not all ended: {events:?}"
    );

    let final_stats = events
        .iter()
        .find_map(|event| match event {
            DaemonEvent::StatsSummary {
                camera_id,
                stats,
                final_update: true,
            } if camera_id == "tracked" => Some(stats),
            _ => None,
        })
        .expect("no final stats summary");
    let tracking = final_stats.tracking.expect("no tracking stats");
    assert_eq!(tracking.active, 0);
    assert_eq!(tracking.started, started_ids.len() as u64);
    assert_eq!(tracking.ended, ended_ids.len() as u64);
    assert_eq!(tracking.started, tracking.ended);
    assert!(final_stats.saved > 0, "tracking changed saved output");
    assert!(
        managed_sidecars(&output_root.join("tracked")).is_empty(),
        "tracking enabled metadata sidecars when metadata was disabled"
    );
    assert!(!managed_jpegs(&output_root.join("tracked")).is_empty());
}

#[test]
fn tracking_looping_file_resets_tracks_on_seek_with_monotonic_ids() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("looping-tracking.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config_path = directory.path().join("looping-tracking.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-tracking-loop"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[tracking]
enabled = true
iou_threshold = 0.25
max_age = 5
min_hits = 2
max_tracks = 16

[[cameras]]
id = "looping"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
loop = true
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    let detector = Arc::new(pharus::resolve_detector(&config.detector).unwrap());
    let (publisher, receiver) = pharus::event_channel(1024);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_consumer = Arc::clone(&seen);
    let consumer = EventConsumer::spawn(receiver, move |event| {
        seen_consumer.lock().unwrap().push(event);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = spawn_camera_with_options(
        config.cameras[0].clone(),
        detector,
        config.output.clone(),
        PipelineConfig::default(),
        Duration::from_secs(15),
        Arc::clone(&shutdown),
        CameraRuntimeOptions {
            stats_interval: Some(Duration::from_secs(60)),
            events: Some(publisher),
            metrics_enabled: false,
            motion: config.motion.clone(),
            tracking: config.tracking.clone(),
        },
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut saw_reset_then_new_track = false;
    while Instant::now() < deadline {
        let mut max_ended_reset = 0u64;
        let mut saw_reset = false;
        for event in seen.lock().unwrap().iter() {
            if let DaemonEvent::TrackLifecycle { camera_id, event } = event {
                if camera_id != "looping" {
                    continue;
                }
                if event.kind == TrackEventKind::Ended
                    && event.reason == Some(TrackEndReason::Reset)
                {
                    saw_reset = true;
                    max_ended_reset = max_ended_reset.max(event.track_id);
                } else if saw_reset
                    && event.kind == TrackEventKind::Started
                    && event.track_id > max_ended_reset
                {
                    saw_reset_then_new_track = true;
                }
            }
        }
        if saw_reset_then_new_track {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
    task.handle.join().unwrap();
    consumer.stop();
    let events = seen.lock().unwrap().clone();
    assert!(
        saw_reset_then_new_track,
        "looping seek did not end tracks and continue with new ids: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DaemonEvent::Error { .. })),
        "looping tracking camera emitted an error: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::StatsSummary { camera_id, stats, final_update: true }
                if camera_id == "looping"
                    && stats.tracking.is_some_and(|tracking| {
                        tracking.active == 0 && tracking.started == tracking.ended
                    })
        )),
        "no final tracking summary after loop shutdown: {events:?}"
    );
}

#[test]
fn tracking_with_motion_gated_static_clip_emits_no_track_events() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("static-tracking.webm");
    make_pattern_video(&video, "black");
    let output_root = directory.path().join("detections");
    let config_path = directory.path().join("static-tracking.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-tracking-motion-static"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[motion]
enabled = true
analysis_width = 32
analysis_height = 24
pixel_threshold = 10
min_changed_ratio = 0.001
hold_seconds = 0.0
evaluation_interval_ms = 0

[tracking]
enabled = true
iou_threshold = 0.25
max_age = 1
min_hits = 2
max_tracks = 16

[[cameras]]
id = "static"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    let detector = Arc::new(pharus::resolve_detector(&config.detector).unwrap());
    let (publisher, receiver) = pharus::event_channel(256);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_consumer = Arc::clone(&seen);
    let consumer = EventConsumer::spawn(receiver, move |event| {
        seen_consumer.lock().unwrap().push(event);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = spawn_camera_with_options(
        config.cameras[0].clone(),
        detector,
        config.output.clone(),
        PipelineConfig::default(),
        Duration::from_secs(15),
        Arc::clone(&shutdown),
        CameraRuntimeOptions {
            stats_interval: Some(Duration::from_secs(60)),
            events: Some(publisher),
            metrics_enabled: false,
            motion: config.motion.clone(),
            tracking: config.tracking.clone(),
        },
    );
    task.handle.join().unwrap();
    consumer.stop();
    let events = seen.lock().unwrap().clone();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DaemonEvent::TrackLifecycle { .. })),
        "motion-gated static clip emitted track events: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::StatsSummary { stats, final_update: true, .. }
                if stats.saved == 0
                    && stats.tracking.is_some_and(|tracking| {
                        tracking.active == 0
                            && tracking.started == 0
                            && tracking.ended == 0
                    })
        )),
        "no zero-track final summary: {events:?}"
    );
    assert!(managed_jpegs(&output_root.join("static")).is_empty());
}

#[test]
fn a_looping_file_keeps_writing_after_eos() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("short.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("looping");
    let config = directory.path().join("pharus.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-loop"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[[cameras]]
id = "looping"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
loop = true
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && pharus::next_free_index(&camera_directory).unwrap_or(1) <= 10
    {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("pharus exited before looping the video: {status}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let next = pharus::next_free_index(&camera_directory).unwrap_or(1);
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    assert!(status.success(), "pharus failed on SIGINT: {status}");
    assert!(next > 10, "the looping file stopped after {next} frames");
}

fn timestamp_names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            parse_timestamped_frame_name(&name)?;
            Some(name)
        })
        .collect();
    names.sort();
    names
}

#[test]
fn timestamp_names_survive_a_daemon_restart() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("timestamp.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("timestamp");
    let config = directory.path().join("pharus.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-timestamp-restart"
gate = false

[output]
root = "{}"
jpeg_quality = 85
naming = "timestamp"

[[cameras]]
id = "timestamp"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();

    let run_daemon = || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let status = wait_for_exit(&mut child, Duration::from_secs(60))
            .expect("pharus did not stop after the short video");
        assert!(status.success(), "pharus failed: {status}");
    };

    run_daemon();
    let first = timestamp_names(&camera_directory);
    assert!(!first.is_empty(), "the first run wrote no frames");

    run_daemon();
    let all = timestamp_names(&camera_directory);
    assert!(all.len() > first.len(), "the restart wrote no new frames");
    for name in &first {
        assert!(
            camera_directory.join(name).exists(),
            "the restart overwrote {name}"
        );
    }
    let unique: std::collections::HashSet<&String> = all.iter().collect();
    assert_eq!(unique.len(), all.len(), "timestamp names repeated");
}

fn run_daemon_to_exit(config: &Path) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(60))
        .expect("pharus did not stop after the short video");
    assert!(status.success(), "pharus failed: {status}");
}

fn run_daemon_capture_stderr(config: &Path) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(60))
        .expect("pharus did not stop after the short video");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "pharus failed: {status}\n{stderr}");
    stderr
}

fn stats_lines(stderr: &str, camera_id: &str) -> Vec<String> {
    let prefix = format!("pharus[{camera_id}]: stats: ");
    stderr
        .lines()
        .filter(|line| line.starts_with(&prefix))
        .map(str::to_string)
        .collect()
}

fn stats_field(line: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    line.split_whitespace()
        .find_map(|part| part.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("stats line has no {key}: {line}"))
        .to_string()
}

#[allow(clippy::too_many_arguments)]
fn write_stats_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    camera_id: &str,
    extra_output: &str,
    extra_camera: &str,
    stats_interval: Option<u64>,
) {
    let stats_line = stats_interval
        .map(|seconds| format!("stats_interval_seconds = {seconds}\n"))
        .unwrap_or_default();
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-stats-test"
gate = false

[output]
root = "{}"
jpeg_quality = 85
{extra_output}

[supervision]
stall_timeout_seconds = 15
{stats_line}

[[cameras]]
id = "{camera_id}"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
{extra_camera}
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
}

#[test]
fn stats_logs_report_native_counters_detections_and_latency() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("stats.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config = directory.path().join("stats.toml");
    write_stats_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "stats",
        "",
        "",
        None,
    );
    let stderr = run_daemon_capture_stderr(&config);

    let camera_directory = output_root.join("stats");
    let jpegs = managed_jpegs(&camera_directory);
    assert!(!jpegs.is_empty(), "the stats run wrote no frames");
    assert!(
        managed_sidecars(&camera_directory).is_empty(),
        "stats enabled metadata sidecars while metadata was disabled"
    );
    let lines = stats_lines(&stderr, "stats");
    let line = lines.last().expect("no stats log line was written");
    assert!(
        stats_field(line, "frames_in").parse::<u64>().unwrap() > 0,
        "{line}"
    );
    assert!(
        stats_field(line, "frames_out").parse::<u64>().unwrap() > 0,
        "{line}"
    );
    assert_eq!(
        stats_field(line, "saved").parse::<u64>().unwrap(),
        jpegs.len() as u64,
        "{line}"
    );
    let detections = stats_field(line, "detections").parse::<u64>().unwrap();
    assert!(detections > 0, "{line}");
    let latency = stats_field(line, "latency_ms").parse::<f64>().unwrap();
    assert!(latency > 0.0, "{line}");
    assert_eq!(stats_field(line, "pruned"), "0", "{line}");
}

#[test]
fn periodic_stats_logs_are_not_per_frame() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("loop.webm");
    make_moving_video(&video, 5);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("periodic");
    let config = directory.path().join("periodic.toml");
    write_stats_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "periodic",
        "",
        "loop = true",
        Some(1),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(4)
        && pharus::next_free_index(&camera_directory).unwrap_or(1) <= 6
    {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("pharus exited before logging periodic stats: {status}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let remaining = Duration::from_millis(2200).saturating_sub(started.elapsed());
    std::thread::sleep(remaining);
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        status.success(),
        "pharus failed on SIGINT: {status}\n{stderr}"
    );
    let lines = stats_lines(&stderr, "periodic");
    assert!(
        lines.len() >= 2,
        "expected periodic and final stats lines, got {lines:?}"
    );
    for line in &lines {
        assert!(line.contains("frames_in="), "{line}");
        assert!(line.contains("dropped="), "{line}");
        assert!(line.contains("saved="), "{line}");
        assert!(line.contains("detections="), "{line}");
        assert!(line.contains("latency_ms="), "{line}");
    }
    assert!(
        pharus::next_free_index(&camera_directory).unwrap() > 6,
        "the looping stats pipeline wrote too few frames"
    );
}

#[test]
fn stats_logs_count_pruning_without_reducing_saved_frames() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("prune.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("prune");
    let expired = write_frame(&camera_directory, 100);
    let expired_sidecar = write_frame_sidecar(&expired);
    let file = fs::OpenOptions::new().write(true).open(&expired).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60))
        .unwrap();
    let config = directory.path().join("prune.toml");
    write_stats_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "prune",
        "retention_days = 7",
        "",
        None,
    );
    let stderr = run_daemon_capture_stderr(&config);

    assert!(!expired.exists(), "the expired frame survived pruning");
    assert!(!expired_sidecar.exists());
    let lines = stats_lines(&stderr, "prune");
    let line = lines.last().expect("no stats log line was written");
    assert_eq!(stats_field(line, "pruned"), "1", "{line}");
    let saved = stats_field(line, "saved").parse::<u64>().unwrap();
    assert!(saved > 0, "{line}");
    let jpegs = managed_jpegs(&camera_directory);
    assert_eq!(saved, jpegs.len() as u64, "{line}");
}

#[test]
fn stats_interval_zero_disables_stats_logs_and_keeps_output() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("disabled.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config = directory.path().join("disabled.toml");
    write_stats_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "disabled",
        "",
        "",
        Some(0),
    );
    let stderr = run_daemon_capture_stderr(&config);

    assert!(
        stats_lines(&stderr, "disabled").is_empty(),
        "stats logs were written while disabled: {stderr}"
    );
    let camera_directory = output_root.join("disabled");
    assert!(!managed_jpegs(&camera_directory).is_empty());
    assert!(managed_sidecars(&camera_directory).is_empty());
}

fn write_metadata_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    naming: &str,
) {
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-metadata-test"
gate = false

[output]
root = "{}"
jpeg_quality = 85
naming = "{naming}"
metadata = true

[[cameras]]
id = "meta"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
}

#[test]
fn metadata_sidecars_match_saved_frames_in_both_naming_modes() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("short.webm");
    make_short_video(&video);

    for naming in ["counter", "timestamp"] {
        let output_root = directory.path().join(format!("detections-{naming}"));
        let config = directory.path().join(format!("pharus-{naming}.toml"));
        write_metadata_config(&config, &model, &labels, &output_root, &video, naming);
        run_daemon_to_exit(&config);

        let camera_directory = output_root.join("meta");
        let jpegs = managed_jpegs(&camera_directory);
        let sidecars = managed_sidecars(&camera_directory);
        assert!(!jpegs.is_empty(), "{naming} mode wrote no frames");
        assert_eq!(
            sidecars.len(),
            jpegs.len(),
            "{naming} mode frame/sidecar count mismatch: frames={jpegs:?} sidecars={sidecars:?}"
        );
        let mut total_detections = 0usize;
        for jpeg in &jpegs {
            let stem = jpeg.strip_suffix(".jpg").unwrap();
            let sidecar = camera_directory.join(format!("{stem}.json"));
            let text = fs::read_to_string(&sidecar)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", sidecar.display()));
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["camera_id"], "meta");
            assert_eq!(value["filename"], jpeg.as_str());
            assert_eq!(value["width"], 320);
            assert_eq!(value["height"], 240);
            let timestamp = value["timestamp"].as_str().unwrap();
            assert!(timestamp.ends_with('Z'), "{timestamp}");
            assert!(value["timestamp_unix_ns"].as_u64().unwrap() > 0);
            if naming == "timestamp" {
                let file_timestamp = jpeg
                    .strip_prefix("frame_")
                    .unwrap()
                    .strip_suffix(".jpg")
                    .unwrap();
                let compact: String = timestamp
                    .chars()
                    .filter(|character| *character != '-' && *character != ':')
                    .collect();
                assert_eq!(compact, file_timestamp);
            }
            let detections = value["detections"].as_array().unwrap();
            total_detections += detections.len();
            for detection in detections {
                let class_id = detection["class_id"].as_u64().unwrap();
                assert!(class_id < 80);
                assert_eq!(
                    detection["label"].as_str().unwrap(),
                    format!("label{class_id}")
                );
                let score = detection["score"].as_f64().unwrap();
                assert!((0.0..=1.0).contains(&score), "score {score}");
                let box_ = &detection["box"];
                let x = box_["x"].as_u64().unwrap();
                let y = box_["y"].as_u64().unwrap();
                let width = box_["width"].as_u64().unwrap();
                let height = box_["height"].as_u64().unwrap();
                assert!(x + width <= 320, "box {box_}");
                assert!(y + height <= 240, "box {box_}");
                let normalized = &detection["normalized_box"];
                let xmin = normalized["xmin"].as_f64().unwrap();
                let ymin = normalized["ymin"].as_f64().unwrap();
                let xmax = normalized["xmax"].as_f64().unwrap();
                let ymax = normalized["ymax"].as_f64().unwrap();
                assert!((0.0..=1.0).contains(&xmin));
                assert!((0.0..=1.0).contains(&ymin));
                assert!((0.0..=1.0).contains(&xmax));
                assert!((0.0..=1.0).contains(&ymax));
                assert!(xmin <= xmax && ymin <= ymax);
            }
        }
        assert!(
            total_detections > 0,
            "{naming} mode produced no detections in metadata"
        );
    }
}

#[test]
fn metadata_sidecars_survive_restarts_and_mode_transitions() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("short.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("meta");
    fs::create_dir_all(&camera_directory).unwrap();
    let unrelated = camera_directory.join("notes.json");
    fs::write(&unrelated, b"keep").unwrap();
    let config = directory.path().join("pharus.toml");

    let snapshot = |names: &[String]| -> Vec<(String, Vec<u8>)> {
        names
            .iter()
            .map(|name| (name.clone(), fs::read(camera_directory.join(name)).unwrap()))
            .collect()
    };
    let assert_snapshot = |snapshot: &[(String, Vec<u8>)]| {
        for (name, bytes) in snapshot {
            assert_eq!(
                &fs::read(camera_directory.join(name)).unwrap(),
                bytes,
                "{name} was overwritten"
            );
        }
    };

    write_metadata_config(&config, &model, &labels, &output_root, &video, "counter");
    run_daemon_to_exit(&config);
    let first_jpegs = managed_jpegs(&camera_directory);
    let first_sidecars = managed_sidecars(&camera_directory);
    assert!(!first_jpegs.is_empty());
    assert_eq!(first_jpegs.len(), first_sidecars.len());
    let first_jpeg_snapshot = snapshot(&first_jpegs);
    let first_sidecar_snapshot = snapshot(&first_sidecars);

    run_daemon_to_exit(&config);
    let second_jpegs = managed_jpegs(&camera_directory);
    let second_sidecars = managed_sidecars(&camera_directory);
    assert!(
        second_jpegs.len() > first_jpegs.len(),
        "the counter restart wrote no new frames"
    );
    assert_eq!(second_jpegs.len(), second_sidecars.len());
    assert_snapshot(&first_jpeg_snapshot);
    assert_snapshot(&first_sidecar_snapshot);

    write_metadata_config(&config, &model, &labels, &output_root, &video, "timestamp");
    run_daemon_to_exit(&config);
    let timestamp_jpegs = managed_jpegs(&camera_directory)
        .into_iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
        .collect::<Vec<_>>();
    let timestamp_sidecars = managed_sidecars(&camera_directory)
        .into_iter()
        .filter(|name| {
            let jpeg = format!("{}.jpg", name.strip_suffix(".json").unwrap());
            parse_timestamped_frame_name(&jpeg).is_some()
        })
        .collect::<Vec<_>>();
    assert!(!timestamp_jpegs.is_empty());
    assert_eq!(timestamp_jpegs.len(), timestamp_sidecars.len());
    assert_snapshot(&first_jpeg_snapshot);
    assert_snapshot(&first_sidecar_snapshot);
    let timestamp_jpeg_snapshot = snapshot(&timestamp_jpegs);
    let timestamp_sidecar_snapshot = snapshot(&timestamp_sidecars);

    run_daemon_to_exit(&config);
    let timestamp_jpegs_after = managed_jpegs(&camera_directory)
        .into_iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
        .collect::<Vec<_>>();
    assert!(timestamp_jpegs_after.len() > timestamp_jpegs.len());
    assert_snapshot(&timestamp_jpeg_snapshot);
    assert_snapshot(&timestamp_sidecar_snapshot);

    write_metadata_config(&config, &model, &labels, &output_root, &video, "counter");
    run_daemon_to_exit(&config);
    let final_jpegs = managed_jpegs(&camera_directory);
    let final_sidecars = managed_sidecars(&camera_directory);
    assert_eq!(final_jpegs.len(), final_sidecars.len());
    assert!(
        final_jpegs.len() > second_jpegs.len(),
        "switching back to counter mode wrote no new frames"
    );
    for name in managed_jpegs(&camera_directory)
        .into_iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
    {
        assert!(timestamp_jpegs_after.contains(&name), "{name} disappeared");
    }
    assert_snapshot(&first_jpeg_snapshot);
    assert_snapshot(&first_sidecar_snapshot);
    assert_snapshot(&timestamp_jpeg_snapshot);
    assert_snapshot(&timestamp_sidecar_snapshot);
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
}

#[allow(clippy::too_many_arguments)]
fn write_label_filter_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    naming: &str,
    metadata: bool,
    label_filter: &[&str],
) {
    let labels_toml = label_filter
        .iter()
        .map(|label| format!("\"{label}\""))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-label-filter-test"
gate = false

[output]
root = "{}"
jpeg_quality = 85
naming = "{naming}"
metadata = {metadata}
label_filter = [{labels_toml}]

[[cameras]]
id = "filtered"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
}

fn sidecar_labels(camera_directory: &Path, jpeg: &str) -> Vec<String> {
    let stem = jpeg.strip_suffix(".jpg").unwrap();
    let sidecar = camera_directory.join(format!("{stem}.json"));
    let text = fs::read_to_string(&sidecar)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", sidecar.display()));
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["detections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|detection| detection["label"].as_str().unwrap().to_string())
        .collect()
}

fn discover_detected_labels(
    directory: &Path,
    model: &Path,
    labels: &Path,
    video: &Path,
) -> HashSet<String> {
    let output_root = directory.join("baseline-detections");
    let config = directory.join("baseline.toml");
    write_metadata_config(&config, model, labels, &output_root, video, "counter");
    run_daemon_to_exit(&config);
    let camera_directory = output_root.join("meta");
    let mut found = HashSet::new();
    for jpeg in managed_jpegs(&camera_directory) {
        found.extend(sidecar_labels(&camera_directory, &jpeg));
    }
    found
}

fn has_pending_files(directory: &Path) -> bool {
    fs::read_dir(directory)
        .map(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("frame_pending"))
            })
        })
        .unwrap_or(false)
}

#[test]
fn label_filter_keeps_only_frames_with_allowed_labels_and_discards_others() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("filter.webm");
    make_short_video(&video);

    let detected = discover_detected_labels(directory.path(), &model, &labels, &video);
    assert!(
        !detected.is_empty(),
        "the baseline run produced no detections"
    );
    let allowed = detected.iter().next().unwrap().clone();
    let rejected = (0..80)
        .map(|index| format!("label{index}"))
        .find(|label| !detected.contains(label))
        .expect("all 80 labels were detected");

    let allowed_root = directory.path().join("allowed-detections");
    let allowed_config = directory.path().join("allowed.toml");
    write_label_filter_config(
        &allowed_config,
        &model,
        &labels,
        &allowed_root,
        &video,
        "counter",
        true,
        &[&allowed],
    );
    run_daemon_to_exit(&allowed_config);
    let allowed_directory = allowed_root.join("filtered");
    let allowed_jpegs = managed_jpegs(&allowed_directory);
    let allowed_sidecars = managed_sidecars(&allowed_directory);
    assert!(
        !allowed_jpegs.is_empty(),
        "the label filter wrote no frames"
    );
    assert_eq!(allowed_jpegs.len(), allowed_sidecars.len());
    assert!(!has_pending_files(&allowed_directory));
    for jpeg in &allowed_jpegs {
        let found = sidecar_labels(&allowed_directory, jpeg);
        assert!(
            found.iter().any(|label| label == &allowed),
            "{jpeg} does not contain the allowed label {allowed}: {found:?}"
        );
    }

    let rejected_root = directory.path().join("rejected-detections");
    let rejected_config = directory.path().join("rejected.toml");
    write_label_filter_config(
        &rejected_config,
        &model,
        &labels,
        &rejected_root,
        &video,
        "counter",
        true,
        &[&rejected],
    );
    run_daemon_to_exit(&rejected_config);
    let rejected_directory = rejected_root.join("filtered");
    assert!(
        managed_jpegs(&rejected_directory).is_empty(),
        "a non-matching label filter saved frames"
    );
    assert!(
        managed_sidecars(&rejected_directory).is_empty(),
        "a non-matching label filter wrote sidecars"
    );
    assert!(!has_pending_files(&rejected_directory));

    let no_metadata_root = directory.path().join("no-metadata-detections");
    let no_metadata_config = directory.path().join("no-metadata.toml");
    write_label_filter_config(
        &no_metadata_config,
        &model,
        &labels,
        &no_metadata_root,
        &video,
        "counter",
        false,
        &[&allowed],
    );
    run_daemon_to_exit(&no_metadata_config);
    let no_metadata_directory = no_metadata_root.join("filtered");
    assert!(
        !managed_jpegs(&no_metadata_directory).is_empty(),
        "label filtering without metadata wrote no frames"
    );
    assert!(
        managed_sidecars(&no_metadata_directory).is_empty(),
        "metadata sidecars were written with metadata disabled"
    );
    assert!(!has_pending_files(&no_metadata_directory));
}

#[test]
fn label_filter_survives_restarts_and_naming_mode_transitions() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("filter.webm");
    make_short_video(&video);
    let detected = discover_detected_labels(directory.path(), &model, &labels, &video);
    assert!(
        !detected.is_empty(),
        "the baseline run produced no detections"
    );
    let allowed = detected.iter().next().unwrap().clone();

    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("filtered");
    let config = directory.path().join("pharus.toml");
    write_label_filter_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "counter",
        true,
        &[&allowed],
    );

    let snapshot = |names: &[String]| -> Vec<(String, Vec<u8>)> {
        names
            .iter()
            .map(|name| (name.clone(), fs::read(camera_directory.join(name)).unwrap()))
            .collect()
    };
    let assert_snapshot = |snapshot: &[(String, Vec<u8>)]| {
        for (name, bytes) in snapshot {
            assert_eq!(
                &fs::read(camera_directory.join(name)).unwrap(),
                bytes,
                "{name} was overwritten"
            );
        }
    };

    run_daemon_to_exit(&config);
    let first_jpegs = managed_jpegs(&camera_directory);
    let first_sidecars = managed_sidecars(&camera_directory);
    assert!(!first_jpegs.is_empty(), "the filtered run wrote no frames");
    assert_eq!(first_jpegs.len(), first_sidecars.len());
    for jpeg in &first_jpegs {
        assert!(sidecar_labels(&camera_directory, jpeg).contains(&allowed));
    }
    let first_jpeg_snapshot = snapshot(&first_jpegs);
    let first_sidecar_snapshot = snapshot(&first_sidecars);

    run_daemon_to_exit(&config);
    let second_jpegs = managed_jpegs(&camera_directory);
    let second_sidecars = managed_sidecars(&camera_directory);
    assert!(
        second_jpegs.len() > first_jpegs.len(),
        "the filtered restart wrote no new frames"
    );
    assert_eq!(second_jpegs.len(), second_sidecars.len());
    assert_snapshot(&first_jpeg_snapshot);
    assert_snapshot(&first_sidecar_snapshot);
    for jpeg in &second_jpegs {
        assert!(sidecar_labels(&camera_directory, jpeg).contains(&allowed));
    }
    assert!(!has_pending_files(&camera_directory));

    write_label_filter_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "timestamp",
        true,
        &[&allowed],
    );
    run_daemon_to_exit(&config);
    let timestamp_jpegs = managed_jpegs(&camera_directory)
        .into_iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
        .collect::<Vec<_>>();
    let timestamp_sidecars = managed_sidecars(&camera_directory)
        .into_iter()
        .filter(|name| {
            let jpeg = format!("{}.jpg", name.strip_suffix(".json").unwrap());
            parse_timestamped_frame_name(&jpeg).is_some()
        })
        .collect::<Vec<_>>();
    assert!(!timestamp_jpegs.is_empty());
    assert_eq!(timestamp_jpegs.len(), timestamp_sidecars.len());
    assert_snapshot(&first_jpeg_snapshot);
    assert_snapshot(&first_sidecar_snapshot);
    let timestamp_jpeg_snapshot = snapshot(&timestamp_jpegs);
    let timestamp_sidecar_snapshot = snapshot(&timestamp_sidecars);
    for jpeg in &timestamp_jpegs {
        assert!(sidecar_labels(&camera_directory, jpeg).contains(&allowed));
    }

    run_daemon_to_exit(&config);
    let timestamp_jpegs_after = managed_jpegs(&camera_directory)
        .into_iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
        .collect::<Vec<_>>();
    assert!(timestamp_jpegs_after.len() > timestamp_jpegs.len());
    assert_snapshot(&timestamp_jpeg_snapshot);
    assert_snapshot(&timestamp_sidecar_snapshot);
    assert!(!has_pending_files(&camera_directory));
}

#[test]
fn label_filter_respects_retention_and_caps() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("filter.webm");
    make_short_video(&video);
    let detected = discover_detected_labels(directory.path(), &model, &labels, &video);
    assert!(
        !detected.is_empty(),
        "the baseline run produced no detections"
    );
    let allowed = detected.iter().next().unwrap().clone();

    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("filtered");
    for number in 1..=5 {
        let frame = write_frame(&camera_directory, number);
        write_frame_sidecar(&frame);
        let file = fs::OpenOptions::new().write(true).open(&frame).unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60))
            .unwrap();
    }
    let expired = write_frame(&camera_directory, 100);
    let expired_sidecar = write_frame_sidecar(&expired);
    let file = fs::OpenOptions::new().write(true).open(&expired).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60))
        .unwrap();
    let unrelated = camera_directory.join("notes.json");
    fs::write(&unrelated, b"keep").unwrap();

    let config = directory.path().join("pharus-retention.toml");
    let labels_toml = format!("\"{allowed}\"");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-label-filter-retention"
gate = false

[output]
root = "{}"
jpeg_quality = 85
metadata = true
label_filter = [{labels_toml}]
max_files_per_camera = 2
retention_days = 7

[[cameras]]
id = "filtered"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    run_daemon_to_exit(&config);

    assert!(!expired.exists(), "an expired frame survived pruning");
    assert!(
        !expired_sidecar.exists(),
        "an expired sidecar survived pruning"
    );
    assert!(unrelated.exists(), "an unrelated JSON file was removed");
    let jpegs = managed_jpegs(&camera_directory);
    let sidecars = managed_sidecars(&camera_directory);
    assert!(!jpegs.is_empty(), "the filtered run wrote no frames");
    assert!(jpegs.len() <= 2, "the per-camera cap left {jpegs:?}");
    assert_eq!(jpegs.len(), sidecars.len());
    for jpeg in &jpegs {
        assert!(sidecar_labels(&camera_directory, jpeg).contains(&allowed));
    }
    assert!(!has_pending_files(&camera_directory));
}

#[allow(clippy::too_many_arguments)]
fn write_raw_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    naming: &str,
    metadata: bool,
    label_filter: &[&str],
    extra_output: &str,
) {
    let labels_toml = label_filter
        .iter()
        .map(|label| format!("\"{label}\""))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-raw-frames-test"
gate = false

[output]
root = "{}"
jpeg_quality = 85
naming = "{naming}"
metadata = {metadata}
raw_frames = true
label_filter = [{labels_toml}]
{extra_output}

[[cameras]]
id = "raw"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
}

fn split_raw_jpegs(directory: &Path) -> (Vec<String>, Vec<String>) {
    let mut annotated = Vec::new();
    let mut raw = Vec::new();
    for name in managed_jpegs(directory) {
        if name.ends_with("_raw.jpg") {
            raw.push(name);
        } else {
            annotated.push(name);
        }
    }
    (annotated, raw)
}

fn raw_name_for(annotated: &str) -> String {
    format!("{}_raw.jpg", annotated.strip_suffix(".jpg").unwrap())
}

fn snapshot_files(directory: &Path, names: &[String]) -> Vec<(String, Vec<u8>)> {
    names
        .iter()
        .map(|name| (name.clone(), fs::read(directory.join(name)).unwrap()))
        .collect()
}

fn assert_snapshot_files(directory: &Path, snapshot: &[(String, Vec<u8>)]) {
    for (name, bytes) in snapshot {
        assert_eq!(
            &fs::read(directory.join(name)).unwrap(),
            bytes,
            "{name} was overwritten"
        );
    }
}

#[test]
fn raw_frames_pair_with_annotated_frames_and_metadata() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("raw.webm");
    make_short_video(&video);
    let detected = discover_detected_labels(directory.path(), &model, &labels, &video);
    assert!(
        !detected.is_empty(),
        "the baseline run produced no detections"
    );
    let allowed = detected.iter().next().unwrap().clone();

    let output_root = directory.path().join("raw-filtered");
    let config = directory.path().join("raw-filtered.toml");
    write_raw_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "counter",
        true,
        &[&allowed],
        "",
    );
    run_daemon_to_exit(&config);
    let camera_directory = output_root.join("raw");
    let (annotated, raw) = split_raw_jpegs(&camera_directory);
    assert!(!annotated.is_empty(), "the raw-frames run wrote no frames");
    assert_eq!(annotated.len(), raw.len());
    for jpeg in &annotated {
        let expected_raw = raw_name_for(jpeg);
        assert!(
            raw.contains(&expected_raw),
            "{jpeg} has no raw counterpart {expected_raw}"
        );
        let annotated_stem = jpeg.strip_suffix(".jpg").unwrap();
        let raw_stem = expected_raw.strip_suffix(".jpg").unwrap();
        let annotated_sidecar = camera_directory.join(format!("{annotated_stem}.json"));
        let raw_sidecar = camera_directory.join(format!("{raw_stem}.json"));
        assert!(annotated_sidecar.exists(), "{jpeg} has no sidecar");
        assert!(raw_sidecar.exists(), "{expected_raw} has no sidecar");
        assert_eq!(
            parse_raw_frame_name(&expected_raw),
            parse_frame_name(jpeg),
            "raw and annotated names do not share a frame identity"
        );
        let raw_value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&raw_sidecar).unwrap()).unwrap();
        assert_eq!(raw_value["filename"], expected_raw.as_str());
        assert!(sidecar_labels(&camera_directory, jpeg).contains(&allowed));
        assert!(sidecar_labels(&camera_directory, &expected_raw).contains(&allowed));
    }
    for raw_jpeg in &raw {
        let annotated_name = format!("{}.jpg", raw_jpeg.strip_suffix("_raw.jpg").unwrap());
        assert_eq!(
            parse_raw_frame_name(raw_jpeg),
            parse_frame_name(&annotated_name),
            "{raw_jpeg} did not parse as a raw frame"
        );
    }
    let differs = annotated.iter().any(|jpeg| {
        fs::read(camera_directory.join(jpeg)).unwrap()
            != fs::read(camera_directory.join(raw_name_for(jpeg))).unwrap()
    });
    assert!(differs, "annotated and raw frames were never different");
    assert!(!has_pending_files(&camera_directory));

    let no_metadata_root = directory.path().join("raw-no-metadata");
    let no_metadata_config = directory.path().join("raw-no-metadata.toml");
    write_raw_config(
        &no_metadata_config,
        &model,
        &labels,
        &no_metadata_root,
        &video,
        "counter",
        false,
        &[],
        "",
    );
    run_daemon_to_exit(&no_metadata_config);
    let no_metadata_directory = no_metadata_root.join("raw");
    let (no_metadata_annotated, no_metadata_raw) = split_raw_jpegs(&no_metadata_directory);
    assert!(!no_metadata_annotated.is_empty());
    assert_eq!(no_metadata_annotated.len(), no_metadata_raw.len());
    assert!(
        managed_sidecars(&no_metadata_directory).is_empty(),
        "metadata sidecars were written for raw frames while metadata was disabled"
    );
    assert!(!has_pending_files(&no_metadata_directory));
}

#[test]
fn raw_frames_survive_restarts_and_naming_mode_transitions() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("raw.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("raw");
    let config = directory.path().join("pharus.toml");
    write_raw_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "counter",
        true,
        &[],
        "",
    );

    run_daemon_to_exit(&config);
    let (first_annotated, first_raw) = split_raw_jpegs(&camera_directory);
    assert!(!first_annotated.is_empty());
    assert_eq!(first_annotated.len(), first_raw.len());
    let counter_files = managed_jpegs(&camera_directory)
        .into_iter()
        .chain(managed_sidecars(&camera_directory))
        .collect::<Vec<_>>();
    let counter_snapshot = snapshot_files(&camera_directory, &counter_files);

    run_daemon_to_exit(&config);
    let (second_annotated, second_raw) = split_raw_jpegs(&camera_directory);
    assert!(second_annotated.len() > first_annotated.len());
    assert_eq!(second_annotated.len(), second_raw.len());
    assert_snapshot_files(&camera_directory, &counter_snapshot);
    assert!(!has_pending_files(&camera_directory));

    write_raw_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "timestamp",
        true,
        &[],
        "",
    );
    run_daemon_to_exit(&config);
    let (all_annotated, all_raw) = split_raw_jpegs(&camera_directory);
    let timestamp_annotated = all_annotated
        .iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
        .cloned()
        .collect::<Vec<_>>();
    assert!(!timestamp_annotated.is_empty());
    assert_eq!(
        all_raw
            .iter()
            .filter(|name| parse_raw_frame_name(name).is_some())
            .count(),
        all_raw.len()
    );
    for jpeg in &timestamp_annotated {
        let expected_raw = raw_name_for(jpeg);
        assert!(all_raw.contains(&expected_raw));
        let annotated_time = parse_timestamped_frame_name(jpeg).unwrap();
        assert_eq!(
            parse_raw_frame_name(&expected_raw),
            Some(pharus::FrameName::Timestamp(annotated_time)),
            "timestamp raw pairing mismatch"
        );
    }
    assert_snapshot_files(&camera_directory, &counter_snapshot);
    let timestamp_files = managed_jpegs(&camera_directory)
        .into_iter()
        .chain(managed_sidecars(&camera_directory))
        .collect::<Vec<_>>();
    let timestamp_snapshot = snapshot_files(&camera_directory, &timestamp_files);

    run_daemon_to_exit(&config);
    let (after_annotated, after_raw) = split_raw_jpegs(&camera_directory);
    let after_timestamp = after_annotated
        .iter()
        .filter(|name| parse_timestamped_frame_name(name).is_some())
        .count();
    assert!(after_timestamp > timestamp_annotated.len());
    assert_eq!(after_annotated.len(), after_raw.len());
    assert_snapshot_files(&camera_directory, &timestamp_snapshot);
    assert!(!has_pending_files(&camera_directory));
}

#[test]
fn raw_frames_respect_retention_and_caps_with_sidecars() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("raw.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("raw");
    let expired = write_frame(&camera_directory, 100);
    let expired_raw = pharus::raw_frame_path(&expired);
    fs::write(&expired_raw, b"raw").unwrap();
    let expired_sidecar = write_frame_sidecar(&expired);
    let expired_raw_sidecar = metadata_sidecar_path(&expired_raw);
    fs::write(&expired_raw_sidecar, b"{}").unwrap();
    for path in [&expired, &expired_raw] {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60))
            .unwrap();
    }
    let unrelated = camera_directory.join("notes.json");
    fs::write(&unrelated, b"keep").unwrap();
    let unrelated_rawish = camera_directory.join("notes_raw.jpg");
    fs::write(&unrelated_rawish, b"keep").unwrap();

    let config = directory.path().join("raw-retention.toml");
    write_raw_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        "counter",
        true,
        &[],
        "max_files_per_camera = 2\nretention_days = 7",
    );
    run_daemon_to_exit(&config);

    assert!(!expired.exists(), "the expired annotated frame survived");
    assert!(!expired_raw.exists(), "the expired raw frame survived");
    assert!(!expired_sidecar.exists());
    assert!(!expired_raw_sidecar.exists());
    assert!(unrelated.exists(), "an unrelated JSON file was removed");
    assert!(unrelated_rawish.exists(), "an unrelated file was removed");
    let (annotated, raw) = split_raw_jpegs(&camera_directory);
    assert!(!annotated.is_empty());
    assert!(
        annotated.len() <= 2,
        "the per-camera cap left {annotated:?}"
    );
    assert_eq!(annotated.len(), raw.len());
    for jpeg in &annotated {
        let expected_raw = raw_name_for(jpeg);
        assert!(raw.contains(&expected_raw));
        let stem = jpeg.strip_suffix(".jpg").unwrap();
        assert!(camera_directory.join(format!("{stem}.json")).exists());
        let raw_stem = expected_raw.strip_suffix(".jpg").unwrap();
        assert!(camera_directory.join(format!("{raw_stem}.json")).exists());
    }
    assert!(!has_pending_files(&camera_directory));
}

fn free_loopback_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

fn metrics_http_get(address: SocketAddr) -> std::io::Result<String> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(500))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn metric_camera_value(body: &str, metric: &str, camera: &str) -> Option<u64> {
    let needle = format!("{metric}{{camera=\"{camera}\"}} ");
    body.lines()
        .find_map(|line| line.strip_prefix(&needle))
        .and_then(|value| value.trim().parse().ok())
}

fn api_http_get(address: SocketAddr, path: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(500))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn api_response_json(response: &str) -> serde_json::Value {
    let (_, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("API response has no header terminator: {response}"));
    serde_json::from_str(body)
        .unwrap_or_else(|error| panic!("API response is not JSON ({error}): {body}"))
}

fn api_http_get_bytes(address: SocketAddr, path: &str) -> std::io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(500))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    Ok(response)
}

fn split_api_binary_response(response: &[u8]) -> (String, Vec<u8>) {
    let position = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("API binary response has no header terminator"));
    let headers = String::from_utf8(response[..position].to_vec()).unwrap();
    (headers, response[position + 4..].to_vec())
}

fn api_request_metric_value(body: &str, route: &str, status: &str) -> u64 {
    let needle = format!("pharus_api_requests_total{{route=\"{route}\",status=\"{status}\"}} ");
    body.lines()
        .find_map(|line| line.strip_prefix(&needle))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or_else(|| panic!("missing API metric series {route}/{status}"))
}

#[allow(clippy::too_many_arguments)]
fn write_metrics_lifecycle_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    enabled: bool,
    bind: SocketAddr,
    loop_camera: bool,
    stats_interval: u64,
) {
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-metrics-lifecycle"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = {stats_interval}

[metrics]
enabled = {enabled}
bind = "{bind}"
event_queue_capacity = 64

[[cameras]]
id = "metrics"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
loop = {loop_camera}
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
}

#[test]
fn metrics_endpoint_exposes_camera_stats_and_stops_with_the_daemon() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("metrics.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config = directory.path().join("metrics.toml");
    let address = free_loopback_address();
    write_metrics_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        true,
        address,
        true,
        0,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut body = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("pharus exited before serving metrics: {status}\n{stderr}");
        }
        if let Ok(response) = metrics_http_get(address) {
            if response.starts_with("HTTP/1.1 200 OK\r\n")
                && response.contains("pharus_camera_up{camera=\"metrics\"} 1")
                && metric_camera_value(&response, "pharus_camera_saved_total", "metrics")
                    .is_some_and(|value| value > 0)
                && metric_camera_value(&response, "pharus_camera_detections_total", "metrics")
                    .is_some_and(|value| value > 0)
            {
                body = Some(response);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let body = body.expect("metrics endpoint did not report a streaming camera with saved frames");
    assert!(body.contains("Content-Type: text/plain; version=0.0.4; charset=utf-8"));
    assert!(body.contains("pharus_camera_frames_in_total{camera=\"metrics\"}"));
    assert!(body.contains("pharus_camera_detections_total{camera=\"metrics\"}"));
    assert!(body.contains("pharus_events_published_total"));
    assert!(body.contains("pharus_event_queue_capacity 64"));

    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        status.success(),
        "pharus failed on SIGINT: {status}\n{stderr}"
    );
    assert!(
        stats_lines(&stderr, "metrics").is_empty(),
        "stats logs were written while stats_interval_seconds was 0: {stderr}"
    );
    assert!(
        TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err(),
        "the metrics listener was still running after shutdown"
    );
    assert!(has_jpeg(&output_root.join("metrics")));
}

#[test]
fn disabled_metrics_does_not_bind_the_configured_address() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("disabled-metrics.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config = directory.path().join("metrics-disabled.toml");
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = occupied.local_addr().unwrap();
    write_metrics_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        false,
        address,
        false,
        60,
    );
    run_daemon_to_exit(&config);
    assert_eq!(occupied.local_addr().unwrap(), address);
    assert!(has_jpeg(&output_root.join("metrics")));
}

#[test]
fn metrics_bind_failure_exits_fast_with_a_clear_error() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = occupied.local_addr().unwrap();
    let config = directory.path().join("metrics-bind-failure.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-metrics-bind-failure"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[metrics]
enabled = true
bind = "{address}"

[[cameras]]
id = "unused"
uri = "file:///does/not/matter.mp4"
detect_fps = 2
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            directory.path().join("detections").display()
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .expect("pharus did not fail fast when the metrics listener could not bind");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !status.success(),
        "pharus started despite a metrics bind failure"
    );
    assert!(stderr.contains("metrics"), "{stderr}");
    assert!(stderr.contains(&address.to_string()), "{stderr}");
    drop(occupied);
}

#[test]
fn camera_supervisor_emits_ordered_typed_events_and_stats_summaries() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("events.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let config_path = directory.path().join("events.toml");
    fs::write(
        &config_path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-events-test"
gate = false

[output]
root = "{}"
jpeg_quality = 85
metadata = true

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 60

[[cameras]]
id = "events"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            video.display()
        ),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    let detector = Arc::new(pharus::resolve_detector(&config.detector).unwrap());
    let (publisher, receiver) = pharus::event_channel(256);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_consumer = Arc::clone(&seen);
    let consumer = EventConsumer::spawn(receiver, move |event| {
        seen_consumer.lock().unwrap().push(event);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let camera = config.cameras[0].clone();
    let task = spawn_camera_with_options(
        camera,
        detector,
        config.output.clone(),
        PipelineConfig::default(),
        Duration::from_secs(15),
        Arc::clone(&shutdown),
        CameraRuntimeOptions {
            stats_interval: Some(Duration::from_secs(60)),
            events: Some(publisher),
            metrics_enabled: false,
            motion: Default::default(),
            tracking: Default::default(),
        },
    );
    task.handle.join().unwrap();
    consumer.stop();
    let events = seen.lock().unwrap().clone();

    let starting = events
        .iter()
        .position(|event| {
            matches!(
                event,
                DaemonEvent::CameraState {
                    camera_id,
                    state: CameraState::Starting,
                    ..
                } if camera_id == "events"
            )
        })
        .expect("no Starting event");
    let streaming = events
        .iter()
        .position(|event| {
            matches!(
                event,
                DaemonEvent::CameraState {
                    camera_id,
                    state: CameraState::Streaming,
                    ..
                } if camera_id == "events"
            )
        })
        .expect("no Streaming event");
    let stopped = events
        .iter()
        .position(|event| {
            matches!(
                event,
                DaemonEvent::CameraState {
                    camera_id,
                    state: CameraState::Stopped,
                    ..
                } if camera_id == "events"
            )
        })
        .expect("no Stopped event");
    assert!(starting < streaming && streaming < stopped, "{events:?}");

    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::FrameSaved { camera_id, filename, .. }
                if camera_id == "events" && filename.starts_with("frame") && filename.ends_with(".jpg")
        )),
        "no FrameSaved event: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::StatsSummary {
                camera_id,
                final_update: true,
                stats,
                ..
            } if camera_id == "events" && stats.saved > 0
        )),
        "no final StatsSummary event: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::DetectionUpdate { camera_id, detections }
                if camera_id == "events" && *detections > 0
        )),
        "no DetectionUpdate event: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DaemonEvent::Error { .. })),
        "unexpected Error event: {events:?}"
    );
}

#[allow(clippy::too_many_arguments)]
fn write_api_lifecycle_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    database: &Path,
    api_enabled: bool,
    api_bind: SocketAddr,
    loop_camera: bool,
    stats_interval: u64,
) {
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-api-lifecycle"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = {stats_interval}

[index]
enabled = true
path = "{}"

[api]
enabled = {api_enabled}
bind = "{api_bind}"
max_connections = 8
request_timeout_ms = 2000
default_limit = 5
max_limit = 20

[[cameras]]
id = "api"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
loop = {loop_camera}
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            database.display(),
            video.display()
        ),
    )
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn write_index_lifecycle_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    database: &Path,
    enabled: bool,
    extra_output: &str,
    stats_interval: u64,
) {
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-index-lifecycle"
gate = false

[output]
root = "{}"
jpeg_quality = 85
{extra_output}

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = {stats_interval}

[index]
enabled = {enabled}
path = "{}"

[[cameras]]
id = "indexed"
uri = "file://{}"
detect_fps = 5
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            database.display(),
            video.display()
        ),
    )
    .unwrap();
}

#[test]
fn index_records_saved_frames_without_sidecars_and_survives_restarts() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("index.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("indexed");
    let database = directory.path().join("state/pharus.sqlite3");
    let config = directory.path().join("index.toml");
    write_index_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        true,
        "",
        0,
    );

    let stderr = run_daemon_capture_stderr(&config);
    assert!(
        stats_lines(&stderr, "indexed").is_empty(),
        "stats logs were written while stats_interval_seconds was 0: {stderr}"
    );
    let jpegs = managed_jpegs(&camera_directory);
    assert!(!jpegs.is_empty(), "the first run saved no frames");
    assert!(
        managed_sidecars(&camera_directory).is_empty(),
        "the index wrote metadata sidecars while output.metadata was false"
    );

    let index = SqliteIndex::open(&database).unwrap();
    let first_frames = index.frames().unwrap();
    assert_eq!(first_frames.len(), jpegs.len());
    for frame in &first_frames {
        assert_eq!(frame.camera_id, "indexed");
        assert!(jpegs.contains(&frame.filename), "{}", frame.filename);
        assert_eq!(frame.raw_filename, None);
        assert_eq!(frame.width, 320);
        assert_eq!(frame.height, 240);
        assert!(frame.timestamp.ends_with('Z'), "{}", frame.timestamp);
        assert!(frame.timestamp_unix_ns > 0);
        assert!(camera_directory.join(&frame.filename).exists());
    }
    let first_names: HashSet<String> = first_frames
        .iter()
        .map(|frame| frame.filename.clone())
        .collect();
    drop(index);

    run_daemon_to_exit(&config);
    let index = SqliteIndex::open(&database).unwrap();
    let all_frames = index.frames().unwrap();
    assert!(
        all_frames.len() > first_frames.len(),
        "the restart did not add frames to the index"
    );
    let all_names: HashSet<&String> = all_frames.iter().map(|frame| &frame.filename).collect();
    assert_eq!(all_names.len(), all_frames.len(), "duplicate filenames");
    for name in &first_names {
        assert!(all_names.contains(name), "the restart lost {name}");
        assert!(
            camera_directory.join(name).exists(),
            "the restart deleted {name}"
        );
    }
    assert!(all_frames
        .windows(2)
        .all(|pair| pair[0].timestamp_unix_ns <= pair[1].timestamp_unix_ns));
}

#[test]
fn disabled_index_writes_no_database_and_keeps_output() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("disabled-index.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let database = directory.path().join("disabled.sqlite3");
    let config = directory.path().join("disabled-index.toml");
    write_index_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        false,
        "",
        60,
    );

    run_daemon_to_exit(&config);
    assert!(!database.exists(), "a disabled index created a database");
    let camera_directory = output_root.join("indexed");
    assert!(!managed_jpegs(&camera_directory).is_empty());
    assert!(managed_sidecars(&camera_directory).is_empty());
}

#[test]
fn index_removes_rows_for_frames_pruned_by_caps() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("prune-index.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("indexed");
    let database = directory.path().join("prune.sqlite3");
    fs::create_dir_all(&camera_directory).unwrap();
    for number in 1..=3 {
        write_frame(&camera_directory, number);
    }

    let mut index = SqliteIndex::open(&database).unwrap();
    for number in 1..=3 {
        let filename = format!("frame{number:08}.jpg");
        let timestamp_unix_ns = 1_700_000_000_000_000_000 + number * 1_000_000_000;
        index
            .record_frame(&IndexedFrame {
                camera_id: "indexed".to_string(),
                filename,
                raw_filename: None,
                timestamp_unix_ns,
                timestamp: pharus::format_utc_timestamp(
                    std::time::UNIX_EPOCH + Duration::from_nanos(timestamp_unix_ns),
                ),
                width: 320,
                height: 240,
                detections: vec![Detection {
                    label: "seeded-label".to_string(),
                    class_id: 0,
                    score: 0.9,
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
                }],
            })
            .unwrap();
    }
    drop(index);

    let config = directory.path().join("prune-index.toml");
    write_index_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        true,
        "max_files_per_camera = 1\n",
        60,
    );
    run_daemon_to_exit(&config);

    let index = SqliteIndex::open(&database).unwrap();
    let frames = index.frames().unwrap();
    assert_eq!(frames.len(), 1, "the cap did not prune indexed frames");
    assert_eq!(frames[0].camera_id, "indexed");
    assert!(
        camera_directory.join(&frames[0].filename).exists(),
        "the indexed frame is missing from disk"
    );
    for number in 1..=3 {
        let seeded = format!("frame{number:08}.jpg");
        assert!(
            frames.iter().all(|frame| frame.filename != seeded),
            "pruned seeded frame {seeded} remains in the index"
        );
    }
    assert!(
        frames
            .iter()
            .flat_map(|frame| &frame.detections)
            .all(|detection| detection.label != "seeded-label"),
        "pruned seeded detections remain in the index"
    );
}

#[test]
fn index_setup_failure_exits_fast_with_a_clear_error() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let blocker = directory.path().join("blocked");
    fs::write(&blocker, b"not a directory").unwrap();
    let database = blocker.join("pharus.sqlite3");
    let config = directory.path().join("bad-index.toml");
    write_index_lifecycle_config(
        &config,
        &model,
        &labels,
        &directory.path().join("detections"),
        Path::new("/does/not/matter.mp4"),
        &database,
        true,
        "",
        60,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .expect("pharus did not fail fast when the SQLite index could not be opened");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(!status.success(), "pharus accepted an unusable index path");
    assert!(stderr.contains("SQLite index"), "{stderr}");
    assert!(stderr.contains(&database.display().to_string()), "{stderr}");
}

#[test]
fn index_matches_detection_sidecars_and_raw_frames() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("raw-index.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("indexed");
    let database = directory.path().join("raw-index.sqlite3");
    let config = directory.path().join("raw-index.toml");
    write_index_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        true,
        "metadata = true\nraw_frames = true\n",
        0,
    );

    run_daemon_to_exit(&config);
    let index = SqliteIndex::open(&database).unwrap();
    let frames = index.frames().unwrap();
    assert!(!frames.is_empty());
    assert_eq!(index.frame_count().unwrap() as usize, frames.len());
    let total_detections: u64 = frames
        .iter()
        .map(|frame| frame.detections.len() as u64)
        .sum();
    assert_eq!(index.detection_count().unwrap(), total_detections);

    for frame in &frames {
        assert!(camera_directory.join(&frame.filename).exists());
        let raw_filename = frame.raw_filename.as_deref().expect("missing raw filename");
        assert!(raw_filename.ends_with("_raw.jpg"), "{raw_filename}");
        assert!(camera_directory.join(raw_filename).exists());
        let sidecar_text = fs::read_to_string(metadata_sidecar_path(
            &camera_directory.join(&frame.filename),
        ))
        .unwrap();
        let sidecar: serde_json::Value = serde_json::from_str(&sidecar_text).unwrap();
        assert_eq!(sidecar["timestamp"], frame.timestamp);
        assert_eq!(sidecar["timestamp_unix_ns"], frame.timestamp_unix_ns);
        assert_eq!(sidecar["width"], frame.width);
        assert_eq!(sidecar["height"], frame.height);
        let sidecar_detections = sidecar["detections"].as_array().unwrap();
        assert_eq!(sidecar_detections.len(), frame.detections.len());
        for (stored, json) in frame.detections.iter().zip(sidecar_detections) {
            assert_eq!(json["label"], stored.label);
            assert_eq!(json["class_id"], stored.class_id);
            assert_eq!(json["box"]["x"], stored.box_.x);
            assert_eq!(json["box"]["y"], stored.box_.y);
            assert_eq!(json["box"]["width"], stored.box_.width);
            assert_eq!(json["box"]["height"], stored.box_.height);
        }
    }
}

#[test]
fn api_serves_indexed_frames_detections_and_stops_with_daemon() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("api.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("api");
    let database = directory.path().join("state/api.sqlite3");
    let config = directory.path().join("api.toml");
    let address = free_loopback_address();
    write_api_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        true,
        address,
        true,
        0,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut matched = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("pharus exited before serving the API: {status}\n{stderr}");
        }
        if let Ok(response) = api_http_get(address, "/frames?limit=20") {
            if response.starts_with("HTTP/1.1 200 OK\r\n") {
                let body = api_response_json(&response);
                if let Some(frame) = body["frames"].as_array().and_then(|frames| {
                    frames
                        .iter()
                        .find(|frame| frame["detection_count"].as_u64().unwrap_or(0) > 0)
                }) {
                    matched = Some((frame.clone(), body));
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let (summary, list_body) = matched.expect("API did not list an indexed frame with detections");
    assert_eq!(list_body["limit"], 20);
    assert_eq!(summary["camera_id"], "api");
    assert_eq!(summary["raw_filename"], serde_json::Value::Null);
    assert_eq!(summary["width"], 320);
    assert_eq!(summary["height"], 240);
    let id = summary["id"].as_i64().expect("frame summary has no id");
    let filename = summary["filename"]
        .as_str()
        .expect("frame summary has no filename")
        .to_string();
    assert!(
        camera_directory.join(&filename).exists(),
        "the API returned a frame that is not on disk: {filename}"
    );

    let response = api_http_get(address, &format!("/frames/{id}")).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.contains("Content-Type: application/json; charset=utf-8"));
    let detail = api_response_json(&response);
    assert_eq!(detail["id"], id);
    assert_eq!(detail["camera_id"], "api");
    assert_eq!(detail["filename"], filename);
    assert_eq!(detail["width"], 320);
    assert_eq!(detail["height"], 240);
    assert!(detail["timestamp"]
        .as_str()
        .is_some_and(|timestamp| timestamp.ends_with('Z')));
    let detections = detail["detections"].as_array().unwrap();
    assert_eq!(
        detections.len() as u64,
        summary["detection_count"].as_u64().unwrap()
    );
    assert!(!detections.is_empty());
    assert!(detections[0]["label"].as_str().is_some());
    assert!(detections[0]["class_id"].as_u64().is_some());
    assert!(detections[0]["score"].as_f64().is_some());
    assert!(detections[0]["box"]["x"].as_u64().is_some());
    assert!(detections[0]["normalized_box"]["xmin"].as_f64().is_some());
    let timestamp_unix_ns = detail["timestamp_unix_ns"].as_u64().unwrap();

    let response = api_http_get(
        address,
        &format!(
            "/frames?camera=api&from_unix_ns={timestamp_unix_ns}&to_unix_ns={timestamp_unix_ns}&limit=20"
        ),
    )
    .unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    let filtered = api_response_json(&response);
    assert!(
        filtered["frames"]
            .as_array()
            .unwrap()
            .iter()
            .any(|frame| frame["id"].as_i64() == Some(id)),
        "the time/camera filter did not return frame {id}: {filtered}"
    );

    let health = api_response_json(&api_http_get(address, "/health").unwrap());
    assert_eq!(health["status"], "ok");
    assert!(health["frames"].as_u64().unwrap() >= 1);
    assert!(health["detections"].as_u64().unwrap() >= 1);

    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        status.success(),
        "pharus failed on SIGINT: {status}\n{stderr}"
    );
    assert!(
        stats_lines(&stderr, "api").is_empty(),
        "stats logs were written while stats_interval_seconds was 0: {stderr}"
    );
    assert!(
        TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err(),
        "the API listener was still running after shutdown"
    );

    let index = SqliteIndex::open(&database).unwrap();
    let frames = index.frames().unwrap();
    assert!(frames.iter().any(|frame| frame.filename == filename));
}

#[test]
fn disabled_api_does_not_bind_the_configured_address() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("disabled-api.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let database = directory.path().join("disabled-api.sqlite3");
    let config = directory.path().join("api-disabled.toml");
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = occupied.local_addr().unwrap();
    write_api_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        false,
        address,
        false,
        60,
    );

    run_daemon_to_exit(&config);
    assert_eq!(occupied.local_addr().unwrap(), address);
    let camera_directory = output_root.join("api");
    assert!(!managed_jpegs(&camera_directory).is_empty());
    assert!(managed_sidecars(&camera_directory).is_empty());
    let index = SqliteIndex::open(&database).unwrap();
    assert!(!index.frames().unwrap().is_empty());
}

#[test]
fn api_bind_failure_exits_fast_with_a_clear_error() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = occupied.local_addr().unwrap();
    let config = directory.path().join("api-bind-failure.toml");
    let database = directory.path().join("api-bind-failure.sqlite3");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-api-bind-failure"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[index]
enabled = true
path = "{}"

[api]
enabled = true
bind = "{address}"

[[cameras]]
id = "unused"
uri = "file:///does/not/matter.mp4"
detect_fps = 2
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            directory.path().join("detections").display(),
            database.display()
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .expect("pharus did not fail fast when the API listener could not bind");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !status.success(),
        "pharus started despite an API bind failure"
    );
    assert!(stderr.contains("API listener"), "{stderr}");
    assert!(stderr.contains(&address.to_string()), "{stderr}");
    assert!(
        database.exists(),
        "the index was not opened before the API bind"
    );
    drop(occupied);
}

#[test]
fn api_enabled_without_index_fails_fast_with_a_clear_error() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let config = directory.path().join("api-without-index.toml");
    fs::write(
        &config,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-api-without-index"
gate = false

[output]
root = "{}"
jpeg_quality = 85

[api]
enabled = true
bind = "127.0.0.1:0"

[[cameras]]
id = "unused"
uri = "file:///does/not/matter.mp4"
detect_fps = 2
width = 320
height = 240
"#,
            model.display(),
            labels.display(),
            directory.path().join("detections").display()
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .expect("pharus did not fail fast when the API was enabled without an index");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !status.success(),
        "pharus accepted an API enabled without an index"
    );
    assert!(
        stderr.contains("api.enabled requires index.enabled"),
        "{stderr}"
    );
}

#[allow(clippy::too_many_arguments)]
fn write_api_media_lifecycle_config(
    path: &Path,
    model: &Path,
    labels: &Path,
    output_root: &Path,
    video: &Path,
    database: &Path,
    api_bind: SocketAddr,
    metrics_bind: SocketAddr,
) {
    fs::write(
        path,
        format!(
            r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.3
shared_key = "pharus-api-media-lifecycle"
gate = false

[output]
root = "{}"
jpeg_quality = 85
raw_frames = true

[supervision]
stall_timeout_seconds = 15
stats_interval_seconds = 0

[index]
enabled = true
path = "{}"

[metrics]
enabled = true
bind = "{}"
event_queue_capacity = 64

[api]
enabled = true
bind = "{}"
max_connections = 8
request_timeout_ms = 2000
default_limit = 5
max_limit = 20
serve_images = true
serve_ui = true

[[cameras]]
id = "api"
uri = "file://{}"
detect_fps = 2
width = 320
height = 240
loop = true
"#,
            model.display(),
            labels.display(),
            output_root.display(),
            database.display(),
            metrics_bind,
            api_bind,
            video.display()
        ),
    )
    .unwrap();
}

#[test]
fn api_serves_indexed_images_cursor_pages_and_metrics_with_the_daemon() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let video = directory.path().join("api-media.webm");
    make_short_video(&video);
    let output_root = directory.path().join("detections");
    let camera_directory = output_root.join("api");
    let database = directory.path().join("state/api-media.sqlite3");
    let config = directory.path().join("api-media.toml");
    let api_address = free_loopback_address();
    let mut metrics_address = free_loopback_address();
    while metrics_address == api_address {
        metrics_address = free_loopback_address();
    }
    write_api_media_lifecycle_config(
        &config,
        &model,
        &labels,
        &output_root,
        &video,
        &database,
        api_address,
        metrics_address,
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_pharus"))
        .arg(&config)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut listed = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("pharus exited before serving API media: {status}\n{stderr}");
        }
        if let Ok(response) = api_http_get(api_address, "/frames?limit=20") {
            if response.starts_with("HTTP/1.1 200 OK\r\n") {
                let body = api_response_json(&response);
                let frames = body["frames"].as_array().cloned().unwrap_or_default();
                let with_raw: Vec<serde_json::Value> = frames
                    .into_iter()
                    .filter(|frame| frame["raw_filename"].is_string())
                    .collect();
                if with_raw.len() >= 3 {
                    listed = Some(with_raw);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let frames = listed.expect("API did not list at least three indexed raw frames");
    let selected = frames[0].clone();
    let selected_id = selected["id"].as_i64().unwrap();
    let selected_filename = selected["filename"].as_str().unwrap().to_string();
    let selected_raw = selected["raw_filename"].as_str().unwrap().to_string();

    let mut cursor = None;
    let mut seen = HashSet::new();
    let mut cursor_pages = 0;
    loop {
        let path = match cursor.as_deref() {
            Some(value) => format!("/frames?limit=2&cursor={value}"),
            None => "/frames?limit=2".to_string(),
        };
        let response = api_http_get(api_address, &path).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        let body = api_response_json(&response);
        let page_frames = body["frames"].as_array().unwrap();
        assert!(!page_frames.is_empty(), "{body}");
        for frame in page_frames {
            let id = frame["id"].as_i64().unwrap();
            assert!(seen.insert(id), "cursor pagination repeated frame id {id}");
        }
        if body["has_more"].as_bool().unwrap() {
            let next = body["next_cursor"].as_str().unwrap();
            assert!(next.starts_with("v1."), "{body}");
            cursor = Some(next.to_string());
            cursor_pages += 1;
            assert!(cursor_pages < 100, "cursor pagination did not terminate");
        } else {
            assert_eq!(body["next_cursor"], serde_json::Value::Null);
            break;
        }
    }
    assert!(
        cursor_pages >= 1,
        "cursor pagination never returned a next cursor"
    );
    assert!(seen.len() >= 3, "cursor pagination returned too few frames");

    let response = api_http_get(api_address, "/frames?cursor=bad").unwrap();
    assert!(
        response.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "{response}"
    );

    let image_response =
        api_http_get_bytes(api_address, &format!("/frames/{selected_id}/image")).unwrap();
    let (headers, image_body) = split_api_binary_response(&image_response);
    assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
    assert!(
        headers.contains("Content-Type: image/jpeg\r\n"),
        "{headers}"
    );
    assert!(
        headers.contains(&format!("Content-Length: {}\r\n", image_body.len())),
        "{headers}"
    );
    assert!(headers.contains("Connection: close"), "{headers}");
    let expected_image = fs::read(camera_directory.join(&selected_filename)).unwrap();
    assert_eq!(image_body, expected_image);

    let raw_response =
        api_http_get_bytes(api_address, &format!("/frames/{selected_id}/raw")).unwrap();
    let (headers, raw_body) = split_api_binary_response(&raw_response);
    assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{headers}");
    assert!(
        headers.contains("Content-Type: image/jpeg\r\n"),
        "{headers}"
    );
    let expected_raw = fs::read(camera_directory.join(&selected_raw)).unwrap();
    assert_eq!(raw_body, expected_raw);

    let detail_response = api_http_get(api_address, &format!("/frames/{selected_id}")).unwrap();
    assert!(
        detail_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{detail_response}"
    );

    let ui_response = api_http_get(api_address, "/ui").unwrap();
    assert!(
        ui_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{ui_response}"
    );
    assert!(
        ui_response.contains("Content-Type: text/html; charset=utf-8\r\n"),
        "{ui_response}"
    );
    assert!(
        ui_response.contains(
            "Content-Security-Policy: default-src 'self'; img-src 'self'; script-src 'self'; style-src 'self'\r\n"
        ),
        "{ui_response}"
    );
    assert!(
        ui_response.contains("X-Content-Type-Options: nosniff\r\n"),
        "{ui_response}"
    );
    let (ui_headers, ui_body) = ui_response.split_once("\r\n\r\n").unwrap();
    assert!(ui_headers.starts_with("HTTP/1.1 200 OK"));
    assert!(ui_body.contains("/ui/assets/app.js"), "{ui_body}");
    assert!(ui_body.contains("/ui/assets/app.css"), "{ui_body}");

    let js_response = api_http_get(api_address, "/ui/assets/app.js").unwrap();
    assert!(
        js_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{js_response}"
    );
    assert!(
        js_response.contains("Content-Type: text/javascript; charset=utf-8\r\n"),
        "{js_response}"
    );
    let css_response = api_http_get(api_address, "/ui/assets/app.css").unwrap();
    assert!(
        css_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{css_response}"
    );
    assert!(
        css_response.contains("Content-Type: text/css; charset=utf-8\r\n"),
        "{css_response}"
    );

    let cameras_response = api_http_get(api_address, "/cameras").unwrap();
    assert!(
        cameras_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{cameras_response}"
    );
    let cameras = api_response_json(&cameras_response);
    let camera_list = cameras["cameras"].as_array().unwrap();
    let camera = camera_list
        .iter()
        .find(|camera| camera["camera_id"] == "api")
        .expect("API helper did not list the indexed camera");
    assert!(camera["frame_count"].as_u64().unwrap() >= 1);
    assert!(camera["latest_timestamp"]
        .as_str()
        .is_some_and(|timestamp| timestamp.ends_with('Z')));
    assert!(camera["latest_timestamp_unix_ns"].as_u64().is_some());

    let labels_response = api_http_get(api_address, "/labels").unwrap();
    assert!(
        labels_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{labels_response}"
    );
    let labels = api_response_json(&labels_response);
    assert!(labels["labels"].is_array(), "{labels}");

    let config_response = api_http_get(api_address, "/config").unwrap();
    assert!(
        config_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{config_response}"
    );
    let config_body = api_response_json(&config_response);
    assert_eq!(config_body["config"]["detector"]["backend"], "cpu");
    assert_eq!(config_body["config"]["output"]["raw_frames"], true);
    assert_eq!(config_body["config"]["api"]["serve_ui"], true);
    assert_eq!(config_body["config"]["cameras"][0]["id"], "api");

    let latest_response = api_http_get(api_address, "/frames?limit=1").unwrap();
    assert!(
        latest_response.starts_with("HTTP/1.1 200 OK\r\n"),
        "{latest_response}"
    );
    let latest = api_response_json(&latest_response);
    assert_eq!(latest["limit"], 1);
    let latest_frames = latest["frames"].as_array().unwrap();
    assert_eq!(latest_frames.len(), 1, "{latest}");
    assert_eq!(latest_frames[0]["camera_id"], "api");

    let metrics_body = metrics_http_get(metrics_address).unwrap();
    assert!(
        metrics_body.starts_with("HTTP/1.1 200 OK\r\n"),
        "{metrics_body}"
    );
    assert!(metrics_body.contains("pharus_camera_up{camera=\"api\"}"));
    assert!(metrics_body.contains("pharus_metrics_requests_total 1"));
    assert!(api_request_metric_value(&metrics_body, "frames", "200") > 0);
    assert!(api_request_metric_value(&metrics_body, "frame_image", "200") > 0);
    assert!(api_request_metric_value(&metrics_body, "frame_raw", "200") > 0);
    assert!(api_request_metric_value(&metrics_body, "frame_detail", "200") > 0);
    assert!(metrics_body.contains("pharus_api_active_connections"));
    assert!(metrics_body.contains("pharus_api_query_errors_total 1"));
    assert!(metrics_body.contains("pharus_api_query_duration_seconds_count"));

    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .expect("pharus did not stop after SIGINT");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        status.success(),
        "pharus failed on SIGINT: {status}\n{stderr}"
    );
    assert!(
        stats_lines(&stderr, "api").is_empty(),
        "stats logs were written while stats_interval_seconds was 0: {stderr}"
    );
    assert!(
        TcpStream::connect_timeout(&api_address, Duration::from_millis(200)).is_err(),
        "the API listener was still running after shutdown"
    );
    assert!(
        TcpStream::connect_timeout(&metrics_address, Duration::from_millis(200)).is_err(),
        "the metrics listener was still running after shutdown"
    );
    assert!(has_jpeg(&camera_directory));
}
