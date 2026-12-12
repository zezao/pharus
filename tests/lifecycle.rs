use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
