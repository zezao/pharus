use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use gstreamer as gst;
use pharus::{parse_timestamped_frame_name, quote_gst, PipelineRunner};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn model_path(name: &str) -> Option<PathBuf> {
    let directory = std::env::var_os("PHARUS_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("models"));
    let path = directory.join(name);
    path.is_file().then_some(path)
}

fn video_path(name: &str) -> Option<PathBuf> {
    let directory = std::env::var_os("PHARUS_VIDEO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("videos"));
    let path = directory.join(name);
    path.is_file().then_some(path)
}

fn write_labels(path: &Path) {
    let mut file = fs::File::create(path).unwrap();
    for index in 0..80 {
        writeln!(file, "label{index}").unwrap();
    }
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
                    .is_some_and(|name| name.starts_with("frame") && name.ends_with(".jpg"))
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

[pipeline]
compositor_latency_ms = 100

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
}

#[test]
fn an_unloadable_model_fails_fast() {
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

#[test]
fn disk_limits_prune_old_frames_across_restarts() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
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
        write_frame(&camera_directory, number);
    }
    let expired = write_frame(&camera_directory, 100);
    let file = fs::OpenOptions::new().write(true).open(&expired).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60))
        .unwrap();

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
    let frames = frame_count();
    assert!(frames <= 5, "the per-camera cap left {frames} frames");
}

fn make_short_video(path: &Path) {
    gst::init().unwrap();
    let description = format!(
        "videotestsrc num-buffers=5 pattern=ball \
         ! video/x-raw,width=320,height=240,framerate=5/1 \
         ! vp8enc deadline=1 ! webmmux ! filesink location={}",
        quote_gst(&path.to_string_lossy())
    );
    let runner = PipelineRunner::build(&description).unwrap();
    runner.play().unwrap();
    runner.wait_for_eos(Duration::from_secs(30)).unwrap();
    runner.stop();
}

#[test]
fn a_looping_file_keeps_writing_after_eos() {
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };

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
