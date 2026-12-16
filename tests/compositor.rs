mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gstreamer as gst;
use pharus::{
    render_pipeline, resolve_detector, Backend, CameraConfig, DetectorConfig, NamingMode,
    OutputSpec, PipelineConfig, PipelineRunner, ResolvedDetector,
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

fn cpu_detector(model: PathBuf, labels: PathBuf) -> ResolvedDetector {
    let config = DetectorConfig {
        backend: Backend::Cpu,
        device: None,
        model,
        labels,
        score_threshold: 0.3,
        shared_key: "pharus-compositor".to_string(),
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

fn frames(directory: &Path) -> Vec<PathBuf> {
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

#[test]
fn real_video_does_not_explode_the_saved_frame_count() {
    gst::init().unwrap();
    let Some(model) = model_path("ssd_mobilenet_v1_coco_quant_postprocess.tflite") else {
        eprintln!("skipping: the CPU test model is not available");
        return;
    };
    let Some(video) = video_path("crowded_city.mp4") else {
        eprintln!("skipping: videos/crowded_city.mp4 is not available");
        return;
    };
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let output_root = directory.path().join("detections");
    let camera = CameraConfig {
        id: "crowded".to_string(),
        uri: format!("file://{}", video.display()),
        detect_fps: 2,
        width: 640,
        height: 360,
        loop_: false,
    };
    fs::create_dir_all(output_root.join(&camera.id)).unwrap();
    let output = OutputSpec {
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
    let detector = Arc::new(cpu_detector(model, labels));
    let description =
        render_pipeline(&detector, &camera, &output, &PipelineConfig::default()).unwrap();
    let runner = PipelineRunner::build(&description).unwrap();
    runner.play().unwrap();
    std::thread::sleep(Duration::from_secs(4));
    runner.stop();

    let frames = frames(&output_root.join(&camera.id));
    assert!(
        !frames.is_empty(),
        "the real-video pipeline wrote no frames"
    );
    assert!(
        frames.len() <= 20,
        "compositor saved {} frames in 4 seconds at 2 fps",
        frames.len()
    );
    let unique = frames
        .iter()
        .filter_map(|path| fs::read(path).ok())
        .collect::<std::collections::HashSet<_>>()
        .len();
    assert!(
        unique * 2 >= frames.len(),
        "compositor repeated {}/{frames_len} frames",
        frames.len() - unique,
        frames_len = frames.len()
    );
}
