use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Result};
use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer_base::subclass::prelude::*;
use gstreamer_base::subclass::BaseTransformMode;
use gstreamer_base::{BaseTransform, BASE_TRANSFORM_FLOW_DROPPED};

use crate::config::{
    MotionConfig, DEFAULT_MOTION_EVALUATION_INTERVAL_MS, DEFAULT_MOTION_HEIGHT,
    DEFAULT_MOTION_HOLD_SECONDS, DEFAULT_MOTION_MIN_CHANGED_RATIO, DEFAULT_MOTION_PIXEL_THRESHOLD,
    DEFAULT_MOTION_WIDTH, MAX_MOTION_DIMENSION, MAX_MOTION_EVALUATION_INTERVAL_MS,
    MAX_MOTION_HOLD_SECONDS, MAX_MOTION_PIXEL_THRESHOLD, MIN_MOTION_DIMENSION,
    MIN_MOTION_PIXEL_THRESHOLD,
};

pub const MOTION_GATE_ELEMENT: &str = "motiongate";
pub const MOTION_GATE_NAME: &str = "motion_gate";

static ELEMENT_REGISTRATION: OnceLock<std::result::Result<(), String>> = OnceLock::new();

pub fn register_motion_gate() -> Result<()> {
    let result = ELEMENT_REGISTRATION.get_or_init(|| {
        if gst::init().is_err() {
            return Err("cannot initialize GStreamer for motion gating".to_string());
        }
        if gst::ElementFactory::find(MOTION_GATE_ELEMENT).is_some() {
            return Ok(());
        }
        gst::Element::register(
            None,
            MOTION_GATE_ELEMENT,
            gst::Rank::NONE,
            MotionGate::static_type(),
        )
        .map_err(|error| format!("cannot register the built-in motiongate element: {error}"))
    });
    match result {
        Ok(()) => Ok(()),
        Err(message) => bail!("{message}"),
    }
}

pub fn register_motion_elements() -> Result<()> {
    register_motion_gate()?;
    crate::score_gate::register_score_gate()
}

pub fn motion_gate_available() -> bool {
    gst::ElementFactory::find(MOTION_GATE_ELEMENT).is_some()
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionDecision {
    pub evaluated: bool,
    pub triggered: bool,
    pub changed_pixels: usize,
    pub changed_ratio: f64,
}

impl MotionDecision {
    fn pass_through() -> Self {
        Self {
            evaluated: false,
            triggered: true,
            changed_pixels: 0,
            changed_ratio: 0.0,
        }
    }

    fn reset_baseline() -> Self {
        Self {
            evaluated: true,
            triggered: false,
            changed_pixels: 0,
            changed_ratio: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
struct LumaFrame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct MotionDetector {
    config: MotionConfig,
    previous: Option<LumaFrame>,
    last_eval_pts_ns: Option<u64>,
    last_motion_pts_ns: Option<u64>,
}

impl MotionDetector {
    pub fn new(config: MotionConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            previous: None,
            last_eval_pts_ns: None,
            last_motion_pts_ns: None,
        })
    }

    pub fn config(&self) -> &MotionConfig {
        &self.config
    }

    pub fn reset(&mut self) {
        self.previous = None;
        self.last_eval_pts_ns = None;
        self.last_motion_pts_ns = None;
    }

    pub fn observe_rgb(
        &mut self,
        rgb: &[u8],
        stride: usize,
        width: u32,
        height: u32,
        timestamp_ns: Option<u64>,
    ) -> MotionDecision {
        if !self.config.enabled {
            return MotionDecision::pass_through();
        }
        let luma = downsample_rgb_to_luma(
            rgb,
            stride,
            width,
            height,
            self.config.analysis_width,
            self.config.analysis_height,
        );
        self.observe_luma(
            &luma,
            self.config.analysis_width,
            self.config.analysis_height,
            timestamp_ns,
        )
    }

    pub fn observe_luma(
        &mut self,
        luma: &[u8],
        width: u32,
        height: u32,
        timestamp_ns: Option<u64>,
    ) -> MotionDecision {
        if !self.config.enabled {
            return MotionDecision::pass_through();
        }
        let total = match (width as usize).checked_mul(height as usize) {
            Some(total) if total > 0 => total,
            _ => return MotionDecision::reset_baseline(),
        };
        if luma.len() != total {
            self.reset();
            return MotionDecision::reset_baseline();
        }

        if let Some(previous) = &self.previous {
            if previous.width != width || previous.height != height {
                self.previous = Some(LumaFrame {
                    width,
                    height,
                    pixels: luma.to_vec(),
                });
                self.last_eval_pts_ns = timestamp_ns;
                self.last_motion_pts_ns = None;
                return MotionDecision::reset_baseline();
            }
        }

        if let (Some(now), Some(last)) = (timestamp_ns, self.last_eval_pts_ns) {
            if now < last {
                self.reset();
            }
        }

        let interval_ns = self.config.evaluation_interval_ms.saturating_mul(1_000_000);
        let should_evaluate = match (interval_ns, timestamp_ns, self.last_eval_pts_ns) {
            (0, _, _) => true,
            (_, Some(now), Some(last)) => now.saturating_sub(last) >= interval_ns,
            (_, _, None) => true,
            (_, None, Some(_)) => true,
        };
        if !should_evaluate {
            let triggered = self.hold_active(timestamp_ns);
            return MotionDecision {
                evaluated: true,
                triggered,
                changed_pixels: 0,
                changed_ratio: 0.0,
            };
        }

        let Some(previous) = &self.previous else {
            self.previous = Some(LumaFrame {
                width,
                height,
                pixels: luma.to_vec(),
            });
            self.last_eval_pts_ns = timestamp_ns;
            self.last_motion_pts_ns = None;
            return MotionDecision::reset_baseline();
        };

        let pixel_threshold = self.config.pixel_threshold as u8;
        let changed_pixels = previous
            .pixels
            .iter()
            .zip(luma.iter())
            .filter(|(before, after)| before.abs_diff(**after) >= pixel_threshold)
            .count();
        let changed_ratio = changed_pixels as f64 / total as f64;
        let ratio = self.config.min_changed_ratio.clamp(0.0, 1.0);
        let required_pixels = ((ratio * total as f64).ceil() as usize).max(1).min(total);
        let motion_now = changed_pixels >= required_pixels;

        self.previous = Some(LumaFrame {
            width,
            height,
            pixels: luma.to_vec(),
        });
        self.last_eval_pts_ns = timestamp_ns;
        if motion_now {
            self.last_motion_pts_ns = timestamp_ns;
        }
        let triggered = motion_now || self.hold_active(timestamp_ns);
        MotionDecision {
            evaluated: true,
            triggered,
            changed_pixels,
            changed_ratio,
        }
    }

    fn hold_active(&self, timestamp_ns: Option<u64>) -> bool {
        let hold_ns = (self.config.hold_seconds * 1_000_000_000.0).max(0.0) as u64;
        match (timestamp_ns, self.last_motion_pts_ns) {
            (Some(now), Some(last_motion)) if now >= last_motion => {
                now.saturating_sub(last_motion) <= hold_ns
            }
            _ => false,
        }
    }
}

pub fn rgb_stride(buffer_len: usize, width: u32, height: u32) -> Option<usize> {
    let min_row = (width as usize).checked_mul(3)?;
    let height = height as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let packed = min_row.checked_mul(height)?;
    if buffer_len == packed {
        return Some(min_row);
    }
    if buffer_len.is_multiple_of(height) {
        let stride = buffer_len / height;
        if stride >= min_row {
            return Some(stride);
        }
    }
    None
}

pub fn downsample_rgb_to_luma(
    rgb: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
) -> Vec<u8> {
    let out_width = out_width.max(1);
    let out_height = out_height.max(1);
    let width = width.max(1);
    let height = height.max(1);
    let mut luma = Vec::with_capacity((out_width * out_height) as usize);
    for y in 0..out_height {
        let source_y =
            (((u64::from(y) * 2 + 1) * u64::from(height)) / (2 * u64::from(out_height))) as usize;
        let source_y = source_y.min(height as usize - 1);
        let row = source_y * stride;
        for x in 0..out_width {
            let source_x =
                (((u64::from(x) * 2 + 1) * u64::from(width)) / (2 * u64::from(out_width))) as usize;
            let source_x = source_x.min(width as usize - 1);
            let offset = row + source_x * 3;
            let (red, green, blue) = match rgb.get(offset..offset + 3) {
                Some(pixel) => (pixel[0], pixel[1], pixel[2]),
                None => (0, 0, 0),
            };
            let value =
                (u32::from(red) * 77 + u32::from(green) * 150 + u32::from(blue) * 29 + 128) >> 8;
            luma.push(value as u8);
        }
    }
    luma
}

mod imp {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    #[derive(Default)]
    pub struct MotionGate {
        analysis_width: AtomicU32,
        analysis_height: AtomicU32,
        pixel_threshold: AtomicU32,
        min_changed_ratio_bits: AtomicU64,
        hold_seconds_bits: AtomicU64,
        evaluation_interval_ms: AtomicU64,
        evaluated_frames: AtomicU64,
        triggered_frames: AtomicU64,
        skipped_frames: AtomicU64,
        runtime: Mutex<GateRuntime>,
    }

    #[derive(Default)]
    struct GateRuntime {
        frame_width: u32,
        frame_height: u32,
        detector: Option<MotionDetector>,
    }

    impl MotionGate {
        fn config_from_properties(&self) -> MotionConfig {
            MotionConfig {
                enabled: true,
                analysis_width: self.analysis_width.load(Ordering::Relaxed),
                analysis_height: self.analysis_height.load(Ordering::Relaxed),
                pixel_threshold: self.pixel_threshold.load(Ordering::Relaxed),
                min_changed_ratio: f64::from_bits(
                    self.min_changed_ratio_bits.load(Ordering::Relaxed),
                ),
                hold_seconds: f64::from_bits(self.hold_seconds_bits.load(Ordering::Relaxed)),
                evaluation_interval_ms: self.evaluation_interval_ms.load(Ordering::Relaxed),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MotionGate {
        const NAME: &'static str = "PharusMotionGate";
        type Type = super::MotionGate;
        type ParentType = BaseTransform;

        fn new() -> Self {
            Self {
                analysis_width: AtomicU32::new(DEFAULT_MOTION_WIDTH),
                analysis_height: AtomicU32::new(DEFAULT_MOTION_HEIGHT),
                pixel_threshold: AtomicU32::new(DEFAULT_MOTION_PIXEL_THRESHOLD),
                min_changed_ratio_bits: AtomicU64::new(DEFAULT_MOTION_MIN_CHANGED_RATIO.to_bits()),
                hold_seconds_bits: AtomicU64::new(DEFAULT_MOTION_HOLD_SECONDS.to_bits()),
                evaluation_interval_ms: AtomicU64::new(DEFAULT_MOTION_EVALUATION_INTERVAL_MS),
                evaluated_frames: AtomicU64::new(0),
                triggered_frames: AtomicU64::new(0),
                skipped_frames: AtomicU64::new(0),
                runtime: Mutex::new(GateRuntime::default()),
            }
        }
    }

    impl ObjectImpl for MotionGate {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecUInt::builder("analysis-width")
                        .blurb("Downscaled luma width used for frame differencing")
                        .default_value(DEFAULT_MOTION_WIDTH)
                        .minimum(MIN_MOTION_DIMENSION)
                        .maximum(MAX_MOTION_DIMENSION)
                        .build(),
                    glib::ParamSpecUInt::builder("analysis-height")
                        .blurb("Downscaled luma height used for frame differencing")
                        .default_value(DEFAULT_MOTION_HEIGHT)
                        .minimum(MIN_MOTION_DIMENSION)
                        .maximum(MAX_MOTION_DIMENSION)
                        .build(),
                    glib::ParamSpecUInt::builder("pixel-threshold")
                        .blurb("Minimum absolute luma difference for a changed pixel")
                        .default_value(DEFAULT_MOTION_PIXEL_THRESHOLD)
                        .minimum(MIN_MOTION_PIXEL_THRESHOLD)
                        .maximum(MAX_MOTION_PIXEL_THRESHOLD)
                        .build(),
                    glib::ParamSpecDouble::builder("min-changed-ratio")
                        .blurb("Minimum fraction of changed pixels required to trigger motion")
                        .default_value(DEFAULT_MOTION_MIN_CHANGED_RATIO)
                        .minimum(0.0)
                        .maximum(1.0)
                        .build(),
                    glib::ParamSpecDouble::builder("hold-seconds")
                        .blurb("How long to keep the detector active after the last motion")
                        .default_value(DEFAULT_MOTION_HOLD_SECONDS)
                        .minimum(0.0)
                        .maximum(MAX_MOTION_HOLD_SECONDS)
                        .build(),
                    glib::ParamSpecUInt64::builder("evaluation-interval-ms")
                        .blurb(
                            "Minimum media time between motion evaluations; 0 evaluates each frame",
                        )
                        .default_value(DEFAULT_MOTION_EVALUATION_INTERVAL_MS)
                        .minimum(0)
                        .maximum(MAX_MOTION_EVALUATION_INTERVAL_MS)
                        .build(),
                    glib::ParamSpecUInt64::builder("evaluated-frames")
                        .blurb("Frames inspected by this motion gate")
                        .read_only()
                        .build(),
                    glib::ParamSpecUInt64::builder("triggered-frames")
                        .blurb("Frames forwarded through this motion gate")
                        .read_only()
                        .build(),
                    glib::ParamSpecUInt64::builder("skipped-frames")
                        .blurb("Frames dropped by this motion gate")
                        .read_only()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "analysis-width" => {
                    if let Ok(value) = value.get::<u32>() {
                        self.analysis_width.store(value, Ordering::Relaxed);
                    }
                }
                "analysis-height" => {
                    if let Ok(value) = value.get::<u32>() {
                        self.analysis_height.store(value, Ordering::Relaxed);
                    }
                }
                "pixel-threshold" => {
                    if let Ok(value) = value.get::<u32>() {
                        self.pixel_threshold.store(value, Ordering::Relaxed);
                    }
                }
                "min-changed-ratio" => {
                    if let Ok(value) = value.get::<f64>() {
                        self.min_changed_ratio_bits
                            .store(value.to_bits(), Ordering::Relaxed);
                    }
                }
                "hold-seconds" => {
                    if let Ok(value) = value.get::<f64>() {
                        self.hold_seconds_bits
                            .store(value.to_bits(), Ordering::Relaxed);
                    }
                }
                "evaluation-interval-ms" => {
                    if let Ok(value) = value.get::<u64>() {
                        self.evaluation_interval_ms.store(value, Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "analysis-width" => self.analysis_width.load(Ordering::Relaxed).to_value(),
                "analysis-height" => self.analysis_height.load(Ordering::Relaxed).to_value(),
                "pixel-threshold" => self.pixel_threshold.load(Ordering::Relaxed).to_value(),
                "min-changed-ratio" => {
                    f64::from_bits(self.min_changed_ratio_bits.load(Ordering::Relaxed)).to_value()
                }
                "hold-seconds" => {
                    f64::from_bits(self.hold_seconds_bits.load(Ordering::Relaxed)).to_value()
                }
                "evaluation-interval-ms" => self
                    .evaluation_interval_ms
                    .load(Ordering::Relaxed)
                    .to_value(),
                "evaluated-frames" => self.evaluated_frames.load(Ordering::Relaxed).to_value(),
                "triggered-frames" => self.triggered_frames.load(Ordering::Relaxed).to_value(),
                "skipped-frames" => self.skipped_frames.load(Ordering::Relaxed).to_value(),
                _ => unreachable!("unknown motiongate property"),
            }
        }
    }

    impl GstObjectImpl for MotionGate {}

    impl ElementImpl for MotionGate {
        fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
            static METADATA: OnceLock<gst::subclass::ElementMetadata> = OnceLock::new();
            Some(METADATA.get_or_init(|| {
                gst::subclass::ElementMetadata::new(
                    "Pharus Motion Gate",
                    "Filter/Video",
                    "Drops RGB video frames when downscaled luma frame differencing detects no motion",
                    "Pharus",
                )
            }))
        }

        fn pad_templates() -> &'static [gst::PadTemplate] {
            static PAD_TEMPLATES: OnceLock<Vec<gst::PadTemplate>> = OnceLock::new();
            PAD_TEMPLATES.get_or_init(|| {
                let caps = gst::Caps::builder("video/x-raw")
                    .field("format", "RGB")
                    .build();
                vec![
                    gst::PadTemplate::new(
                        "sink",
                        gst::PadDirection::Sink,
                        gst::PadPresence::Always,
                        &caps,
                    )
                    .unwrap(),
                    gst::PadTemplate::new(
                        "src",
                        gst::PadDirection::Src,
                        gst::PadPresence::Always,
                        &caps,
                    )
                    .unwrap(),
                ]
            })
        }
    }

    impl BaseTransformImpl for MotionGate {
        const MODE: BaseTransformMode = BaseTransformMode::AlwaysInPlace;
        const PASSTHROUGH_ON_SAME_CAPS: bool = false;
        const TRANSFORM_IP_ON_PASSTHROUGH: bool = false;

        fn set_caps(
            &self,
            incaps: &gst::Caps,
            outcaps: &gst::Caps,
        ) -> std::result::Result<(), gst::LoggableError> {
            let structure = incaps.structure(0).ok_or_else(|| {
                gst::loggable_error!(gst::CAT_RUST, "motiongate needs raw video caps")
            })?;
            let format: String = structure.get("format").map_err(|_| {
                gst::loggable_error!(gst::CAT_RUST, "motiongate needs a raw video format")
            })?;
            if format != "RGB" {
                return Err(gst::loggable_error!(
                    gst::CAT_RUST,
                    "motiongate only accepts RGB frames"
                ));
            }
            let width: i32 = structure.get("width").map_err(|_| {
                gst::loggable_error!(gst::CAT_RUST, "motiongate needs a video width")
            })?;
            let height: i32 = structure.get("height").map_err(|_| {
                gst::loggable_error!(gst::CAT_RUST, "motiongate needs a video height")
            })?;
            if width <= 0 || height <= 0 {
                return Err(gst::loggable_error!(
                    gst::CAT_RUST,
                    "motiongate needs positive frame dimensions"
                ));
            }
            let detector = MotionDetector::new(self.config_from_properties()).map_err(|_| {
                gst::loggable_error!(gst::CAT_RUST, "motiongate configuration is out of range")
            })?;
            {
                let mut runtime = self
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.frame_width = width as u32;
                runtime.frame_height = height as u32;
                runtime.detector = Some(detector);
            }
            self.parent_set_caps(incaps, outcaps)
        }

        fn transform_ip(
            &self,
            buffer: &mut gst::BufferRef,
        ) -> std::result::Result<gst::FlowSuccess, gst::FlowError> {
            let discont = buffer.flags().contains(gst::BufferFlags::DISCONT);
            let timestamp_ns = buffer.pts().map(|pts| pts.nseconds());
            let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
            let data = map.as_slice();
            let mut runtime = self
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let width = runtime.frame_width;
            let height = runtime.frame_height;
            let stride = rgb_stride(data.len(), width, height).ok_or(gst::FlowError::Error)?;
            let Some(detector) = runtime.detector.as_mut() else {
                return Err(gst::FlowError::NotNegotiated);
            };
            if discont {
                detector.reset();
            }
            let decision = detector.observe_rgb(data, stride, width, height, timestamp_ns);
            drop(runtime);
            drop(map);
            self.evaluated_frames.fetch_add(1, Ordering::Relaxed);
            if decision.triggered {
                self.triggered_frames.fetch_add(1, Ordering::Relaxed);
                Ok(gst::FlowSuccess::Ok)
            } else {
                self.skipped_frames.fetch_add(1, Ordering::Relaxed);
                Ok(BASE_TRANSFORM_FLOW_DROPPED)
            }
        }
    }
}

glib::wrapper! {
    pub struct MotionGate(ObjectSubclass<imp::MotionGate>)
        @extends BaseTransform, gst::Element, gst::Object;
}

impl MotionGate {
    pub fn new(name: Option<&str>) -> Self {
        glib::Object::builder().property("name", name).build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(enabled: bool) -> MotionConfig {
        MotionConfig {
            enabled,
            analysis_width: 10,
            analysis_height: 10,
            pixel_threshold: 20,
            min_changed_ratio: 0.01,
            hold_seconds: 0.0,
            evaluation_interval_ms: 0,
        }
    }

    #[test]
    fn disabled_motion_gate_passes_frames_through() {
        let mut detector = MotionDetector::new(config(false)).unwrap();
        let decision = detector.observe_luma(&[0; 100], 10, 10, Some(0));
        assert!(!decision.evaluated);
        assert!(decision.triggered);
        let changed = detector.observe_luma(&[255; 100], 10, 10, Some(1_000_000));
        assert!(changed.triggered);
        assert_eq!(changed.changed_pixels, 0);
    }

    #[test]
    fn first_frame_is_baseline_and_static_frames_do_not_trigger() {
        let mut detector = MotionDetector::new(config(true)).unwrap();
        let first = detector.observe_luma(&[10; 100], 10, 10, Some(0));
        assert!(first.evaluated);
        assert!(!first.triggered);
        assert_eq!(first.changed_pixels, 0);
        let second = detector.observe_luma(&[10; 100], 10, 10, Some(1_000_000));
        assert!(!second.triggered);
        assert_eq!(second.changed_pixels, 0);
    }

    #[test]
    fn movement_triggers_and_noise_below_threshold_is_ignored() {
        let mut detector = MotionDetector::new(config(true)).unwrap();
        detector.observe_luma(&[50; 100], 10, 10, Some(0));
        let noisy: Vec<u8> = (0..100)
            .map(|index| if index == 0 { 65 } else { 50 })
            .collect();
        assert!(
            !detector
                .observe_luma(&noisy, 10, 10, Some(500_000))
                .triggered
        );
        let mut moved = vec![50u8; 100];
        moved[0] = 90;
        moved[1] = 90;
        let decision = detector.observe_luma(&moved, 10, 10, Some(1_000_000));
        assert!(decision.triggered);
        assert_eq!(decision.changed_pixels, 2);
    }

    #[test]
    fn threshold_sensitivity_controls_diff_detection() {
        let mut sensitive = MotionDetector::new(config(true)).unwrap();
        sensitive.observe_luma(&[100; 100], 10, 10, Some(0));
        let mut changed = vec![100u8; 100];
        changed[0] = 130;
        changed[1] = 130;
        assert!(
            sensitive
                .observe_luma(&changed, 10, 10, Some(1_000_000))
                .triggered
        );

        let mut less_sensitive_config = config(true);
        less_sensitive_config.pixel_threshold = 40;
        let mut less_sensitive = MotionDetector::new(less_sensitive_config).unwrap();
        less_sensitive.observe_luma(&[100; 100], 10, 10, Some(0));
        assert!(
            !less_sensitive
                .observe_luma(&changed, 10, 10, Some(1_000_000))
                .triggered
        );
    }

    #[test]
    fn minimum_changed_area_controls_triggering() {
        let mut minimum_config = config(true);
        minimum_config.min_changed_ratio = 0.02;
        let mut detector = MotionDetector::new(minimum_config).unwrap();
        detector.observe_luma(&[0; 100], 10, 10, Some(0));
        let one_pixel = {
            let mut pixels = vec![0u8; 100];
            pixels[0] = 100;
            pixels
        };
        assert!(
            !detector
                .observe_luma(&one_pixel, 10, 10, Some(1_000_000))
                .triggered
        );

        detector.reset();
        detector.observe_luma(&[0; 100], 10, 10, Some(2_000_000));
        let two_pixels = {
            let mut pixels = vec![0u8; 100];
            pixels[0] = 100;
            pixels[1] = 100;
            pixels
        };
        assert!(
            detector
                .observe_luma(&two_pixels, 10, 10, Some(3_000_000))
                .triggered
        );

        let mut zero_ratio = config(true);
        zero_ratio.min_changed_ratio = 0.0;
        let mut zero = MotionDetector::new(zero_ratio).unwrap();
        zero.observe_luma(&[0; 100], 10, 10, Some(0));
        assert!(
            zero.observe_luma(&one_pixel, 10, 10, Some(1_000_000))
                .triggered
        );
    }

    #[test]
    fn dimension_changes_and_resets_rebaseline_without_triggering() {
        let mut dimension_config = config(true);
        dimension_config.min_changed_ratio = 0.1;
        let mut detector = MotionDetector::new(dimension_config).unwrap();
        detector.observe_luma(&[0; 100], 10, 10, Some(0));
        let changed = detector.observe_luma(&[0; 25], 5, 5, Some(1_000_000));
        assert!(!changed.triggered);
        assert_eq!(changed.changed_pixels, 0);
        let mut moved = vec![0u8; 25];
        moved[0] = 200;
        assert!(
            !detector
                .observe_luma(&moved, 5, 5, Some(2_000_000))
                .triggered
        );
        let mut second = moved.clone();
        second[1] = 200;
        second[2] = 200;
        second[3] = 200;
        assert!(
            detector
                .observe_luma(&second, 5, 5, Some(3_000_000))
                .triggered
        );

        detector.reset();
        let mut moved_again = vec![0u8; 25];
        moved_again[0] = 100;
        assert!(
            !detector
                .observe_luma(&moved_again, 5, 5, Some(4_000_000))
                .triggered
        );
    }

    #[test]
    fn hold_time_extends_triggering_after_motion_stops() {
        let mut hold_config = config(true);
        hold_config.hold_seconds = 1.0;
        let mut detector = MotionDetector::new(hold_config).unwrap();
        detector.observe_luma(&[0; 100], 10, 10, Some(0));
        let mut moved = vec![0u8; 100];
        moved[0] = 100;
        moved[1] = 100;
        assert!(
            detector
                .observe_luma(&moved, 10, 10, Some(1_000_000_000))
                .triggered
        );
        assert!(
            detector
                .observe_luma(&moved, 10, 10, Some(1_500_000_000))
                .triggered
        );
        assert!(
            !detector
                .observe_luma(&moved, 10, 10, Some(2_500_000_000))
                .triggered
        );
    }

    #[test]
    fn evaluation_interval_skips_diff_work_between_evaluations() {
        let mut interval_config = config(true);
        interval_config.evaluation_interval_ms = 500;
        let mut detector = MotionDetector::new(interval_config).unwrap();
        detector.observe_luma(&[0; 100], 10, 10, Some(0));
        let mut moved = vec![0u8; 100];
        moved[0] = 100;
        moved[1] = 100;
        let skipped = detector.observe_luma(&moved, 10, 10, Some(100_000_000));
        assert!(!skipped.triggered);
        assert_eq!(skipped.changed_pixels, 0);
        let evaluated = detector.observe_luma(&moved, 10, 10, Some(500_000_000));
        assert!(evaluated.triggered);
        assert_eq!(evaluated.changed_pixels, 2);
    }

    #[test]
    fn timestamp_rewind_rebaselines_instead_of_holding_forever() {
        let mut hold_config = config(true);
        hold_config.hold_seconds = 10.0;
        let mut detector = MotionDetector::new(hold_config).unwrap();
        detector.observe_luma(&[0; 100], 10, 10, Some(1_000_000_000));
        let mut moved = vec![0u8; 100];
        moved[0] = 100;
        moved[1] = 100;
        assert!(
            detector
                .observe_luma(&moved, 10, 10, Some(2_000_000_000))
                .triggered
        );
        let reset = detector.observe_luma(&[0; 100], 10, 10, Some(0));
        assert!(!reset.triggered);
    }

    #[test]
    fn downsampling_uses_center_samples_and_luma_weights() {
        let rgb = vec![255u8, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let luma = downsample_rgb_to_luma(&rgb, 6, 2, 2, 2, 2);
        assert_eq!(luma, vec![77, 149, 29, 255]);

        let padded = vec![
            1, 1, 1, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 0, 0,
        ];
        assert_eq!(rgb_stride(padded.len(), 4, 2), None);
        let rgb = [10u8; 4 * 3 * 2];
        assert_eq!(rgb_stride(rgb.len(), 4, 2), Some(12));
    }
}
