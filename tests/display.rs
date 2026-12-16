//! Tiled display test for the inter-pipeline video path.
//!
//! The test needs the `inter` plugin from `gstreamer1.0-plugins-bad`. It skips
//! cleanly when `intervideosink` or `intervideosrc` is missing.

mod common;

use std::time::{Duration, Instant};

use gstreamer as gst;

use pharus::pipeline::PipelineEvent;
use pharus::{render_display_pipeline, CameraConfig, PipelineRunner};

fn camera(id: &str) -> CameraConfig {
    CameraConfig {
        id: id.to_string(),
        uri: format!("file:///tmp/{id}.mp4"),
        detect_fps: 5,
        width: 320,
        height: 240,
        loop_: false,
    }
}

fn inter_video_available() -> bool {
    gst::ElementFactory::find("intervideosrc").is_some()
        && gst::ElementFactory::find("intervideosink").is_some()
}

#[test]
fn tiled_display_runs_with_two_intervideo_channels() {
    gst::init().unwrap();
    if !inter_video_available() {
        common::skip_required("the GStreamer inter plugin is not available");
        return;
    }

    let cameras = [camera("cam0"), camera("cam1")];
    let display =
        PipelineRunner::build(&render_display_pipeline(&cameras, "fakesink", None).unwrap())
            .unwrap();
    let first = PipelineRunner::build(
        "videotestsrc is-live=true num-buffers=200 pattern=ball \
         ! video/x-raw,width=320,height=240,framerate=10/1 \
         ! intervideosink channel=\"cam0\" sync=false",
    )
    .unwrap();
    let second = PipelineRunner::build(
        "videotestsrc is-live=true num-buffers=200 pattern=smpte \
         ! video/x-raw,width=320,height=240,framerate=10/1 \
         ! intervideosink channel=\"cam1\" sync=false",
    )
    .unwrap();

    display.play().unwrap();
    first.play().unwrap();
    second.play().unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        for runner in [&display, &first, &second] {
            if let Some(PipelineEvent::Error(error)) =
                runner.poll_event(Duration::from_millis(100)).unwrap()
            {
                panic!("pipeline error: {error}");
            }
        }
    }

    first.stop();
    second.stop();
    display.stop();
}

#[test]
fn tiled_display_stays_alive_before_cameras_start() {
    gst::init().unwrap();
    if !inter_video_available() {
        common::skip_required("the GStreamer inter plugin is not available");
        return;
    }

    let cameras = [camera("cam0"), camera("cam1")];
    let display =
        PipelineRunner::build(&render_display_pipeline(&cameras, "fakesink", None).unwrap())
            .unwrap();
    display.play().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let event = display.poll_event(Duration::from_millis(10)).unwrap();
    display.stop();
    assert!(
        event.is_none(),
        "display stopped before cameras started: {event:?}"
    );
}
