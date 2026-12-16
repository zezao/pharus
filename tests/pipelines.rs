mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gstreamer as gst;
use pharus::{
    parse_timestamped_frame_name, quote_gst, rename_saved_frame, render_pipeline,
    render_pipeline_with_features_and_motion, resolve_detector, saved_frame, Backend, CameraConfig,
    DetectorConfig, Device, DisplayTarget, MotionConfig, NamingMode, OutputSpec, PipelineConfig,
    PipelineRunner, ResolvedDetector,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn model_path(name: &str) -> Option<PathBuf> {
    let path = exempt_model_path(name);
    if path.is_none() && common::require_all() {
        panic!("required test model is not available: {name}");
    }
    path
}

fn exempt_model_path(name: &str) -> Option<PathBuf> {
    let directory = std::env::var_os("PHARUS_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("models"));
    let path = directory.join(name);
    path.is_file().then_some(path)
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

fn make_video(path: &Path, pattern: &str) {
    let description = format!(
        "videotestsrc num-buffers=10 pattern={pattern} \
         ! video/x-raw,width=320,height=240,framerate=10/1 \
         ! vp8enc deadline=1 ! webmmux ! filesink location={}",
        quote_gst(&path.to_string_lossy())
    );
    let runner = PipelineRunner::build(&description).unwrap();
    runner.play().unwrap();
    runner.wait_for_eos(Duration::from_secs(30)).unwrap();
    runner.stop();
}

fn cpu_detector(model: PathBuf, labels: PathBuf, gate: bool, shared_key: &str) -> ResolvedDetector {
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
        gate: Some(gate),
    };
    resolve_detector(&config).unwrap()
}

fn coral_yolo_detector(model: PathBuf, labels: PathBuf, shared_key: &str) -> ResolvedDetector {
    let config = DetectorConfig {
        backend: Backend::Edgetpu,
        device: Some(Device::Usb),
        model,
        labels,
        score_threshold: 0.25,
        shared_key: shared_key.to_string(),
        input_width: None,
        input_height: None,
        decoder_mode: None,
        output_order: None,
        output_type: None,
        output_scale: None,
        output_zero_point: None,
        decoder_option3: None,
        gate_score_tensor: None,
        gate: Some(false),
    };
    resolve_detector(&config).unwrap()
}

fn camera(id: &str, uri: &Path, width: u32, height: u32) -> CameraConfig {
    CameraConfig {
        id: id.to_string(),
        uri: format!("file://{}", uri.display()),
        detect_fps: 10,
        width,
        height,
        loop_: false,
    }
}

fn run_two_pipelines(
    detector: Arc<ResolvedDetector>,
    first: CameraConfig,
    second: CameraConfig,
    output_root: &Path,
) -> (PathBuf, PathBuf) {
    let first_directory = output_root.join(&first.id);
    let second_directory = output_root.join(&second.id);
    let output = OutputSpec {
        root: output_root.to_path_buf(),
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
    fs::create_dir_all(&first_directory).unwrap();
    fs::create_dir_all(&second_directory).unwrap();
    let first_description =
        render_pipeline(&detector, &first, &output, &PipelineConfig::default()).unwrap();
    let second_description =
        render_pipeline(&detector, &second, &output, &PipelineConfig::default()).unwrap();
    let first_runner = PipelineRunner::build(&first_description)
        .unwrap_or_else(|error| panic!("{error:#}\n{first_description}"));
    let second_runner = PipelineRunner::build(&second_description)
        .unwrap_or_else(|error| panic!("{error:#}\n{second_description}"));

    first_runner.play().unwrap();
    second_runner.play().unwrap();

    let result = (|| {
        first_runner.wait_for_eos(Duration::from_secs(120))?;
        second_runner.wait_for_eos(Duration::from_secs(120))
    })();
    first_runner.stop();
    second_runner.stop();
    result.unwrap();

    (first_directory, second_directory)
}

fn first_jpeg(directory: &Path) -> Vec<u8> {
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
    let first = frames
        .first()
        .unwrap_or_else(|| panic!("no JPEG written to {}", directory.display()));
    fs::read(first).unwrap()
}

fn coral_present() -> bool {
    if std::env::var_os("PHARUS_TEST_DISABLE_CORAL").is_some() {
        return false;
    }
    if Path::new("/dev/apex_0").exists() {
        return true;
    }
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else {
        return false;
    };
    for entry in entries.flatten() {
        let directory = entry.path();
        let vendor = fs::read_to_string(directory.join("idVendor")).unwrap_or_default();
        let product = fs::read_to_string(directory.join("idProduct")).unwrap_or_default();
        let id = format!("{}:{}", vendor.trim(), product.trim());
        if id == "18d1:9302" || id == "1a6e:089a" {
            return true;
        }
    }
    false
}

#[test]
fn changing_the_model_changes_the_rendered_pipeline() {
    let Some(yolo_model) = exempt_model_path("yolov5s-int8-96_edgetpu.tflite") else {
        eprintln!("skipping: the YOLOv5 model is not available");
        return;
    };
    let Some(ssd_model) =
        exempt_model_path("ssd_mobilenet_v2_coco_quant_postprocess_edgetpu.tflite")
    else {
        eprintln!("skipping: the SSD model is not available");
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);

    let yolo_detector = resolve_detector(&DetectorConfig {
        backend: Backend::Edgetpu,
        device: Some(Device::Usb),
        model: yolo_model,
        labels: labels.clone(),
        score_threshold: 0.25,
        shared_key: "pharus-model-yolo".to_string(),
        input_width: None,
        input_height: None,
        decoder_mode: None,
        output_order: None,
        output_type: None,
        output_scale: None,
        output_zero_point: None,
        decoder_option3: None,
        gate_score_tensor: None,
        gate: Some(false),
    })
    .unwrap();
    let ssd_detector = resolve_detector(&DetectorConfig {
        backend: Backend::Edgetpu,
        device: Some(Device::Usb),
        model: ssd_model,
        labels,
        score_threshold: 0.3,
        shared_key: "pharus-model-ssd".to_string(),
        input_width: None,
        input_height: None,
        decoder_mode: None,
        output_order: None,
        output_type: None,
        output_scale: None,
        output_zero_point: None,
        decoder_option3: None,
        gate_score_tensor: None,
        gate: Some(false),
    })
    .unwrap();

    assert_eq!(yolo_detector.input_width, 96);
    assert_eq!(yolo_detector.decoder_mode, "yolov5");
    assert!(yolo_detector.dequantization.is_some());
    assert_eq!(ssd_detector.input_width, 300);
    assert_eq!(ssd_detector.decoder_mode, "mobilenet-ssd-postprocess");
    assert!(ssd_detector.dequantization.is_none());

    let output = OutputSpec {
        root: directory.path().join("detections"),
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
    let camera = camera("model", &directory.path().join("clip.webm"), 320, 240);
    let yolo_pipeline =
        render_pipeline(&yolo_detector, &camera, &output, &PipelineConfig::default()).unwrap();
    let ssd_pipeline =
        render_pipeline(&ssd_detector, &camera, &output, &PipelineConfig::default()).unwrap();
    assert!(yolo_pipeline.contains("tensor_transform mode=arithmetic"));
    assert!(yolo_pipeline.contains("option1=\"yolov5\""));
    assert!(yolo_pipeline.contains("option5=96:96"));
    assert!(!ssd_pipeline.contains("tensor_transform"));
    assert!(ssd_pipeline.contains("option1=\"mobilenet-ssd-postprocess\""));
    assert!(ssd_pipeline.contains("option5=300:300"));
}

#[test]
fn motion_gated_static_pipeline_keeps_display_and_raw_branches_live() {
    gst::init().unwrap();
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
    let video = directory.path().join("static.webm");
    make_video(&video, "black");

    let detector = Arc::new(cpu_detector(model, labels, true, "pharus-motion-static"));
    let output = OutputSpec {
        root: directory.path().join("detections"),
        jpeg_quality: 85,
        naming: NamingMode::Counter,
        start_index: 1,
        display: Some(DisplayTarget::Sink("fakesink".to_string())),
        max_files: None,
        cooldown_seconds: None,
        metadata: true,
        label_filter: Vec::new(),
        raw_frames: true,
    };
    let camera = camera("motionstatic", &video, 320, 240);
    let camera_directory = output.root.join(&camera.id);
    fs::create_dir_all(&camera_directory).unwrap();
    let motion = MotionConfig {
        enabled: true,
        analysis_width: 32,
        analysis_height: 24,
        pixel_threshold: 10,
        min_changed_ratio: 0.001,
        hold_seconds: 0.5,
        evaluation_interval_ms: 0,
    };
    let description = render_pipeline_with_features_and_motion(
        &detector,
        &camera,
        &output,
        &PipelineConfig::default(),
        false,
        false,
        &motion,
    )
    .unwrap();
    let runner = PipelineRunner::build(&description)
        .unwrap_or_else(|error| panic!("{error:#}\n{description}"));
    runner.play().unwrap();
    let result = runner.wait_for_eos(Duration::from_secs(120));
    runner.stop();
    result.unwrap();

    let written: Vec<PathBuf> = fs::read_dir(&camera_directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert!(
        written.is_empty(),
        "the static motion-gated clip wrote frames: {written:?}"
    );
}

#[test]
fn two_cpu_pipelines_share_a_key_and_reach_eos() {
    gst::init().unwrap();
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
    let first_video = directory.path().join("first.webm");
    let second_video = directory.path().join("second.webm");
    make_video(&first_video, "ball");
    make_video(&second_video, "smpte");

    let detector = Arc::new(cpu_detector(model, labels, false, "pharus-cpu-shared"));
    let output_root = directory.path().join("detections");
    let (first_directory, second_directory) = run_two_pipelines(
        detector,
        camera("cam0", &first_video, 320, 240),
        camera("cam1", &second_video, 320, 240),
        &output_root,
    );

    let first_frame = first_jpeg(&first_directory);
    let second_frame = first_jpeg(&second_directory);
    assert_ne!(
        first_frame, second_frame,
        "both cameras produced the same frame"
    );
}

#[test]
fn gated_cpu_pipeline_reaches_eos() {
    gst::init().unwrap();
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
    let video = directory.path().join("gated.webm");
    make_video(&video, "ball");

    let detector = Arc::new(cpu_detector(model, labels, true, "pharus-cpu-gated"));
    let output = OutputSpec {
        root: directory.path().join("detections"),
        jpeg_quality: 85,
        naming: NamingMode::Counter,
        start_index: 1,
        display: Some(pharus::pipeline::DisplayTarget::Sink(
            "fakesink".to_string(),
        )),
        max_files: None,
        cooldown_seconds: None,
        metadata: false,
        label_filter: Vec::new(),
        raw_frames: false,
    };
    fs::create_dir_all(output.root.join("gated")).unwrap();
    let description = render_pipeline(
        &detector,
        &camera("gated", &video, 320, 240),
        &output,
        &PipelineConfig::default(),
    )
    .unwrap();
    let runner = PipelineRunner::build(&description)
        .unwrap_or_else(|error| panic!("{error:#}\n{description}"));
    runner.play().unwrap();
    let result = runner.wait_for_eos(Duration::from_secs(120));
    runner.stop();
    result.unwrap();
}

#[test]
fn cooldown_limits_saved_frames() {
    gst::init().unwrap();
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
    let video = directory.path().join("cooldown.webm");
    make_video(&video, "ball");

    let detector = Arc::new(cpu_detector(model, labels, false, "pharus-cpu-cooldown"));
    let output = OutputSpec {
        root: directory.path().join("detections"),
        jpeg_quality: 85,
        naming: NamingMode::Counter,
        start_index: 1,
        display: None,
        max_files: None,
        cooldown_seconds: Some(2),
        metadata: false,
        label_filter: Vec::new(),
        raw_frames: false,
    };
    let camera_directory = output.root.join("cooldown");
    fs::create_dir_all(&camera_directory).unwrap();
    let description = render_pipeline(
        &detector,
        &camera("cooldown", &video, 320, 240),
        &output,
        &PipelineConfig::default(),
    )
    .unwrap();
    let runner = PipelineRunner::build(&description)
        .unwrap_or_else(|error| panic!("{error:#}\n{description}"));
    runner.play().unwrap();
    let result = runner.wait_for_eos(Duration::from_secs(120));
    runner.stop();
    result.unwrap();

    let frames = fs::read_dir(&camera_directory)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("frame") && name.ends_with(".jpg"))
        })
        .count();
    assert!(frames > 0, "the cooldown pipeline wrote no frames");
    assert!(frames <= 2, "the cooldown pipeline saved {frames} frames");
}

fn drain_timestamped_messages(
    runner: &PipelineRunner,
    camera_directory: &Path,
    renamed: &mut Vec<PathBuf>,
) {
    while let Some(message) = runner.poll_message(Duration::ZERO) {
        match rename_saved_frame(&message, camera_directory, SystemTime::now()) {
            Ok(Some(target)) => renamed.push(target),
            Ok(None) => {}
            Err(error) => panic!("cannot rename a saved frame: {error:#}"),
        }
    }
}

fn run_timestamped_pipeline(
    detector: &ResolvedDetector,
    camera: &CameraConfig,
    output: &OutputSpec,
) -> Vec<PathBuf> {
    let description =
        render_pipeline(detector, camera, output, &PipelineConfig::default()).unwrap();
    let camera_directory = output.root.join(&camera.id);
    let runner = PipelineRunner::build(&description)
        .unwrap_or_else(|error| panic!("{error:#}\n{description}"));
    runner.play().unwrap();
    let mut renamed = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if Instant::now() >= deadline {
            runner.stop();
            panic!("timed out waiting for the timestamped pipeline");
        }
        let Some(message) = runner.poll_message(Duration::from_millis(100)) else {
            continue;
        };
        match message.view() {
            gst::MessageView::Eos(_) => break,
            gst::MessageView::Error(error) => {
                runner.stop();
                panic!("pipeline error: {}", error.error());
            }
            gst::MessageView::Element(_) => {
                if let Some(target) =
                    rename_saved_frame(&message, &camera_directory, SystemTime::now()).unwrap()
                {
                    renamed.push(target);
                }
            }
            _ => {}
        }
    }
    runner.stop();
    drain_timestamped_messages(&runner, &camera_directory, &mut renamed);
    renamed
}

#[test]
fn timestamped_multifilesink_messages_rename_frames() {
    gst::init().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let camera_directory = directory.path().join("cam0");
    fs::create_dir_all(&camera_directory).unwrap();
    let location = camera_directory.join("frame_pending%08d.jpg");
    let description = format!(
        "videotestsrc num-buffers=3 pattern=black \
         ! video/x-raw,width=32,height=32,framerate=10/1 \
         ! jpegenc quality=85 ! multifilesink location={} index=1 post-messages=true",
        quote_gst(&location.to_string_lossy())
    );
    let runner = PipelineRunner::build(&description).unwrap();
    runner.play().unwrap();
    let mut renamed = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if Instant::now() >= deadline {
            runner.stop();
            panic!("timed out waiting for multifilesink messages");
        }
        let Some(message) = runner.poll_message(Duration::from_millis(100)) else {
            continue;
        };
        match message.view() {
            gst::MessageView::Eos(_) => break,
            gst::MessageView::Error(error) => {
                runner.stop();
                panic!("pipeline error: {}", error.error());
            }
            gst::MessageView::Element(_) => {
                if let Some(saved) = saved_frame(&message) {
                    assert!(saved.filename.starts_with(&camera_directory));
                    assert!(saved.index >= 1);
                    let target = rename_saved_frame(&message, &camera_directory, SystemTime::now())
                        .unwrap()
                        .expect("the multifilesink message was not recognized");
                    renamed.push(target);
                }
            }
            _ => {}
        }
    }
    runner.stop();
    drain_timestamped_messages(&runner, &camera_directory, &mut renamed);

    assert_eq!(renamed.len(), 3);
    let mut names: Vec<String> = renamed
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_string())
        .collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 3, "timestamp names repeated");
    for name in &names {
        assert!(parse_timestamped_frame_name(name).is_some(), "{name}");
    }
    let pending = fs::read_dir(&camera_directory)
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("frame_pending"))
        });
    assert!(!pending, "a pending frame was not renamed");
}

#[test]
fn timestamp_pipeline_writes_unique_frames_across_restarts() {
    gst::init().unwrap();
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
    make_video(&video, "ball");

    let detector = Arc::new(cpu_detector(model, labels, false, "pharus-timestamp"));
    let output = OutputSpec {
        root: directory.path().join("detections"),
        jpeg_quality: 85,
        naming: NamingMode::Timestamp,
        start_index: 1,
        display: None,
        max_files: None,
        cooldown_seconds: None,
        metadata: false,
        label_filter: Vec::new(),
        raw_frames: false,
    };
    let camera = camera("timestamp", &video, 320, 240);
    fs::create_dir_all(output.root.join(&camera.id)).unwrap();

    let first = run_timestamped_pipeline(&detector, &camera, &output);
    assert!(!first.is_empty(), "the first run wrote no frames");
    let second = run_timestamped_pipeline(&detector, &camera, &output);
    assert!(!second.is_empty(), "the second run wrote no frames");
    for path in &first {
        assert!(path.exists(), "a first-run frame was overwritten");
    }

    let mut names: Vec<String> = first
        .iter()
        .chain(second.iter())
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_string())
        .collect();
    let count = names.len();
    names.sort();
    names.dedup();
    assert_eq!(
        names.len(),
        count,
        "timestamp names repeated across restarts"
    );
    for name in &names {
        assert!(parse_timestamped_frame_name(name).is_some(), "{name}");
    }
}

#[test]
fn two_coral_pipelines_share_a_key_and_reach_eos() {
    gst::init().unwrap();
    let Some(model) = exempt_model_path("yolov5s-int8-96_edgetpu.tflite") else {
        eprintln!("skipping: the EdgeTPU test model is not available");
        return;
    };
    if !coral_present() {
        eprintln!("skipping: no Coral EdgeTPU is visible");
        return;
    }
    if skip_without_nnstreamer() {
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let labels = directory.path().join("labels.txt");
    write_labels(&labels);
    let first_video = directory.path().join("first.webm");
    let second_video = directory.path().join("second.webm");
    make_video(&first_video, "ball");
    make_video(&second_video, "smpte");

    let detector = Arc::new(coral_yolo_detector(model, labels, "pharus-coral-shared"));
    let output_root = directory.path().join("detections");
    let (first_directory, second_directory) = run_two_pipelines(
        detector,
        camera("coral0", &first_video, 320, 240),
        camera("coral1", &second_video, 320, 240),
        &output_root,
    );

    let first_frame = first_jpeg(&first_directory);
    let second_frame = first_jpeg(&second_directory);
    assert_ne!(
        first_frame, second_frame,
        "both cameras produced the same frame"
    );
}
