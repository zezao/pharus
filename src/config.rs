use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Edgetpu,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Usb,
    Pci,
}

impl Device {
    pub fn custom_property(self) -> &'static str {
        match self {
            Device::Usb => "device_type:usb",
            Device::Pci => "device_type:pci",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DetectorConfig {
    pub backend: Backend,
    #[serde(default)]
    pub device: Option<Device>,
    pub model: PathBuf,
    pub labels: PathBuf,
    pub score_threshold: f32,
    #[serde(default = "default_shared_key")]
    pub shared_key: String,
    #[serde(default)]
    pub input_width: Option<u32>,
    #[serde(default)]
    pub input_height: Option<u32>,
    #[serde(default)]
    pub decoder_mode: Option<String>,
    #[serde(default)]
    pub output_order: Option<String>,
    #[serde(default)]
    pub output_type: Option<String>,
    #[serde(default)]
    pub output_scale: Option<f64>,
    #[serde(default)]
    pub output_zero_point: Option<i64>,
    #[serde(default)]
    pub decoder_option3: Option<String>,
    #[serde(default)]
    pub gate_score_tensor: Option<u32>,
    #[serde(default)]
    pub gate: Option<bool>,
}

fn default_shared_key() -> String {
    "pharus-detector".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    #[default]
    Tiled,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NamingMode {
    #[default]
    Counter,
    Timestamp,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OutputConfig {
    pub root: PathBuf,
    pub jpeg_quality: u32,
    #[serde(default)]
    pub naming: NamingMode,
    #[serde(default)]
    pub display: bool,
    #[serde(default)]
    pub display_mode: DisplayMode,
    #[serde(default = "default_display_sink")]
    pub display_sink: String,
    #[serde(default)]
    pub display_columns: Option<u32>,
    #[serde(default)]
    pub max_files_per_camera: Option<u32>,
    #[serde(default)]
    pub retention_days: Option<u32>,
    #[serde(default)]
    pub cooldown_seconds: Option<u32>,
    #[serde(default)]
    pub metadata: bool,
    #[serde(default)]
    pub label_filter: Vec<String>,
    #[serde(default)]
    pub raw_frames: bool,
}

fn default_display_sink() -> String {
    "autovideosink".to_string()
}

impl OutputConfig {
    pub fn validate(&self) -> Result<()> {
        if !(1..=100).contains(&self.jpeg_quality) {
            bail!("output.jpeg_quality must be between 1 and 100");
        }
        if self.root.as_os_str().is_empty() {
            bail!("output.root must not be empty");
        }
        if self.display_columns == Some(0) {
            bail!("output.display_columns must be positive");
        }
        if self.max_files_per_camera == Some(0) {
            bail!("output.max_files_per_camera must be positive");
        }
        if self.retention_days == Some(0) {
            bail!("output.retention_days must be positive");
        }
        if self.cooldown_seconds == Some(0) {
            bail!("output.cooldown_seconds must be positive");
        }
        if self
            .label_filter
            .iter()
            .any(|label| label.trim().is_empty())
        {
            bail!("output.label_filter entries must not be empty");
        }
        if self.display {
            if self.display_sink.trim().is_empty() {
                bail!("output.display_sink must not be empty");
            }
            if !is_safe_element_name(&self.display_sink) {
                bail!("output.display_sink must be a GStreamer element factory name");
            }
        }
        Ok(())
    }
}

pub const DEFAULT_MOTION_WIDTH: u32 = 64;
pub const DEFAULT_MOTION_HEIGHT: u32 = 48;
pub const DEFAULT_MOTION_PIXEL_THRESHOLD: u32 = 25;
pub const DEFAULT_MOTION_MIN_CHANGED_RATIO: f64 = 0.02;
pub const DEFAULT_MOTION_HOLD_SECONDS: f64 = 2.0;
pub const DEFAULT_MOTION_EVALUATION_INTERVAL_MS: u64 = 0;
pub const MIN_MOTION_DIMENSION: u32 = 8;
pub const MAX_MOTION_DIMENSION: u32 = 320;
pub const MIN_MOTION_PIXEL_THRESHOLD: u32 = 1;
pub const MAX_MOTION_PIXEL_THRESHOLD: u32 = 255;
pub const MAX_MOTION_HOLD_SECONDS: f64 = 300.0;
pub const MAX_MOTION_EVALUATION_INTERVAL_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct MotionConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_motion_width")]
    pub analysis_width: u32,
    #[serde(default = "default_motion_height")]
    pub analysis_height: u32,
    #[serde(default = "default_motion_pixel_threshold")]
    pub pixel_threshold: u32,
    #[serde(default = "default_motion_min_changed_ratio")]
    pub min_changed_ratio: f64,
    #[serde(default = "default_motion_hold_seconds")]
    pub hold_seconds: f64,
    #[serde(default = "default_motion_evaluation_interval_ms")]
    pub evaluation_interval_ms: u64,
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            analysis_width: default_motion_width(),
            analysis_height: default_motion_height(),
            pixel_threshold: default_motion_pixel_threshold(),
            min_changed_ratio: default_motion_min_changed_ratio(),
            hold_seconds: default_motion_hold_seconds(),
            evaluation_interval_ms: default_motion_evaluation_interval_ms(),
        }
    }
}

impl MotionConfig {
    pub fn validate(&self) -> Result<()> {
        if !(MIN_MOTION_DIMENSION..=MAX_MOTION_DIMENSION).contains(&self.analysis_width) {
            bail!(
                "motion.analysis_width must be between {MIN_MOTION_DIMENSION} and {MAX_MOTION_DIMENSION}"
            );
        }
        if !(MIN_MOTION_DIMENSION..=MAX_MOTION_DIMENSION).contains(&self.analysis_height) {
            bail!(
                "motion.analysis_height must be between {MIN_MOTION_DIMENSION} and {MAX_MOTION_DIMENSION}"
            );
        }
        if !(MIN_MOTION_PIXEL_THRESHOLD..=MAX_MOTION_PIXEL_THRESHOLD)
            .contains(&self.pixel_threshold)
        {
            bail!(
                "motion.pixel_threshold must be between {MIN_MOTION_PIXEL_THRESHOLD} and {MAX_MOTION_PIXEL_THRESHOLD}"
            );
        }
        if !self.min_changed_ratio.is_finite() || !(0.0..=1.0).contains(&self.min_changed_ratio) {
            bail!("motion.min_changed_ratio must be between 0.0 and 1.0");
        }
        if !self.hold_seconds.is_finite()
            || self.hold_seconds < 0.0
            || self.hold_seconds > MAX_MOTION_HOLD_SECONDS
        {
            bail!("motion.hold_seconds must be between 0 and {MAX_MOTION_HOLD_SECONDS}");
        }
        if self.evaluation_interval_ms > MAX_MOTION_EVALUATION_INTERVAL_MS {
            bail!(
                "motion.evaluation_interval_ms must be between 0 and {MAX_MOTION_EVALUATION_INTERVAL_MS}"
            );
        }
        Ok(())
    }
}

fn default_motion_width() -> u32 {
    DEFAULT_MOTION_WIDTH
}

fn default_motion_height() -> u32 {
    DEFAULT_MOTION_HEIGHT
}

fn default_motion_pixel_threshold() -> u32 {
    DEFAULT_MOTION_PIXEL_THRESHOLD
}

fn default_motion_min_changed_ratio() -> f64 {
    DEFAULT_MOTION_MIN_CHANGED_RATIO
}

fn default_motion_hold_seconds() -> f64 {
    DEFAULT_MOTION_HOLD_SECONDS
}

fn default_motion_evaluation_interval_ms() -> u64 {
    DEFAULT_MOTION_EVALUATION_INTERVAL_MS
}

pub const DEFAULT_TRACKING_IOU_THRESHOLD: f64 = 0.3;
pub const DEFAULT_TRACKING_MAX_AGE: u32 = 5;
pub const DEFAULT_TRACKING_MIN_HITS: u32 = 2;
pub const DEFAULT_TRACKING_MAX_TRACKS: usize = 64;
pub const MAX_TRACKING_MAX_AGE: u32 = 1000;
pub const MAX_TRACKING_MIN_HITS: u32 = 1000;
pub const MAX_TRACKING_MAX_TRACKS: usize = 1024;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct TrackingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_tracking_iou_threshold")]
    pub iou_threshold: f64,
    #[serde(default = "default_tracking_max_age")]
    pub max_age: u32,
    #[serde(default = "default_tracking_min_hits")]
    pub min_hits: u32,
    #[serde(default = "default_tracking_max_tracks")]
    pub max_tracks: usize,
}

impl Default for TrackingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            iou_threshold: default_tracking_iou_threshold(),
            max_age: default_tracking_max_age(),
            min_hits: default_tracking_min_hits(),
            max_tracks: default_tracking_max_tracks(),
        }
    }
}

impl TrackingConfig {
    pub fn validate(&self) -> Result<()> {
        if !self.iou_threshold.is_finite() || self.iou_threshold <= 0.0 || self.iou_threshold > 1.0
        {
            bail!("tracking.iou_threshold must be in (0, 1]");
        }
        if self.max_age > MAX_TRACKING_MAX_AGE {
            bail!("tracking.max_age must be between 0 and {MAX_TRACKING_MAX_AGE}");
        }
        if self.min_hits == 0 || self.min_hits > MAX_TRACKING_MIN_HITS {
            bail!("tracking.min_hits must be between 1 and {MAX_TRACKING_MIN_HITS}");
        }
        if self.max_tracks == 0 || self.max_tracks > MAX_TRACKING_MAX_TRACKS {
            bail!("tracking.max_tracks must be between 1 and {MAX_TRACKING_MAX_TRACKS}");
        }
        Ok(())
    }
}

fn default_tracking_iou_threshold() -> f64 {
    DEFAULT_TRACKING_IOU_THRESHOLD
}

fn default_tracking_max_age() -> u32 {
    DEFAULT_TRACKING_MAX_AGE
}

fn default_tracking_min_hits() -> u32 {
    DEFAULT_TRACKING_MIN_HITS
}

fn default_tracking_max_tracks() -> usize {
    DEFAULT_TRACKING_MAX_TRACKS
}

pub const DEFAULT_STATS_INTERVAL_SECONDS: u64 = 60;
pub const DEFAULT_METRICS_BIND: &str = "127.0.0.1:9100";
pub const DEFAULT_EVENT_QUEUE_CAPACITY: usize = 256;
pub const DEFAULT_INDEX_PATH: &str = "pharus-index.sqlite3";
pub const DEFAULT_API_BIND: &str = "127.0.0.1:8080";
pub const DEFAULT_API_MAX_CONNECTIONS: usize = 16;
pub const DEFAULT_API_REQUEST_TIMEOUT_MS: u64 = 2000;
pub const DEFAULT_API_DEFAULT_LIMIT: usize = 50;
pub const DEFAULT_API_MAX_LIMIT: usize = 200;
pub const MAX_API_CONNECTIONS: usize = 256;
pub const MAX_API_REQUEST_TIMEOUT_MS: u64 = 60_000;
pub const MAX_API_LIMIT: usize = 1000;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ApiConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_api_bind")]
    pub bind: String,
    #[serde(default = "default_api_max_connections")]
    pub max_connections: usize,
    #[serde(default = "default_api_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_api_default_limit")]
    pub default_limit: usize,
    #[serde(default = "default_api_max_limit")]
    pub max_limit: usize,
    #[serde(default)]
    pub serve_images: bool,
    #[serde(default)]
    pub serve_ui: bool,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_api_bind(),
            max_connections: default_api_max_connections(),
            request_timeout_ms: default_api_request_timeout_ms(),
            default_limit: default_api_default_limit(),
            max_limit: default_api_max_limit(),
            serve_images: false,
            serve_ui: false,
        }
    }
}

impl ApiConfig {
    pub fn validate(&self) -> Result<()> {
        if self.max_connections == 0 || self.max_connections > MAX_API_CONNECTIONS {
            bail!("api.max_connections must be between 1 and {MAX_API_CONNECTIONS}");
        }
        if self.request_timeout_ms == 0 || self.request_timeout_ms > MAX_API_REQUEST_TIMEOUT_MS {
            bail!("api.request_timeout_ms must be between 1 and {MAX_API_REQUEST_TIMEOUT_MS}");
        }
        if self.max_limit == 0 || self.max_limit > MAX_API_LIMIT {
            bail!("api.max_limit must be between 1 and {MAX_API_LIMIT}");
        }
        if self.default_limit == 0 || self.default_limit > self.max_limit {
            bail!(
                "api.default_limit must be between 1 and api.max_limit ({})",
                self.max_limit
            );
        }
        if self.serve_ui && !self.enabled {
            bail!("api.serve_ui requires api.enabled = true and index.enabled = true");
        }
        self.bind_addr()?;
        Ok(())
    }

    pub fn bind_addr(&self) -> Result<SocketAddr> {
        self.bind.parse::<SocketAddr>().with_context(|| {
            format!(
                "api.bind must be an IP:PORT socket address, got {:?}",
                self.bind
            )
        })
    }
}

fn default_api_bind() -> String {
    DEFAULT_API_BIND.to_string()
}

fn default_api_max_connections() -> usize {
    DEFAULT_API_MAX_CONNECTIONS
}

fn default_api_request_timeout_ms() -> u64 {
    DEFAULT_API_REQUEST_TIMEOUT_MS
}

fn default_api_default_limit() -> usize {
    DEFAULT_API_DEFAULT_LIMIT
}

fn default_api_max_limit() -> usize {
    DEFAULT_API_MAX_LIMIT
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IndexConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_index_path")]
    pub path: PathBuf,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            path: default_index_path(),
        }
    }
}

impl IndexConfig {
    pub fn validate(&self) -> Result<()> {
        if self.path.as_os_str().is_empty() {
            bail!("index.path must not be empty");
        }
        if self.enabled && self.path.is_dir() {
            bail!(
                "index.path must be a SQLite file path, got a directory: {}",
                self.path.display()
            );
        }
        Ok(())
    }
}

fn default_index_path() -> PathBuf {
    PathBuf::from(DEFAULT_INDEX_PATH)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MetricsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_metrics_bind")]
    pub bind: String,
    #[serde(default = "default_event_queue_capacity")]
    pub event_queue_capacity: usize,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_metrics_bind(),
            event_queue_capacity: default_event_queue_capacity(),
        }
    }
}

impl MetricsConfig {
    pub fn validate(&self) -> Result<()> {
        if self.event_queue_capacity == 0 {
            bail!("metrics.event_queue_capacity must be positive");
        }
        self.bind_addr()?;
        Ok(())
    }

    pub fn bind_addr(&self) -> Result<SocketAddr> {
        self.bind.parse::<SocketAddr>().with_context(|| {
            format!(
                "metrics.bind must be an IP:PORT socket address, got {:?}",
                self.bind
            )
        })
    }
}

fn default_metrics_bind() -> String {
    DEFAULT_METRICS_BIND.to_string()
}

fn default_event_queue_capacity() -> usize {
    DEFAULT_EVENT_QUEUE_CAPACITY
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SupervisionConfig {
    #[serde(default = "default_stall_timeout")]
    pub stall_timeout_seconds: u64,
    #[serde(default = "default_stats_interval")]
    pub stats_interval_seconds: u64,
}

impl Default for SupervisionConfig {
    fn default() -> Self {
        Self {
            stall_timeout_seconds: default_stall_timeout(),
            stats_interval_seconds: default_stats_interval(),
        }
    }
}

fn default_stall_timeout() -> u64 {
    15
}

fn default_stats_interval() -> u64 {
    DEFAULT_STATS_INTERVAL_SECONDS
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PipelineConfig {
    #[serde(default = "default_compositor_latency_ms")]
    pub compositor_latency_ms: u64,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            compositor_latency_ms: default_compositor_latency_ms(),
        }
    }
}

fn default_compositor_latency_ms() -> u64 {
    100
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CameraConfig {
    pub id: String,
    pub uri: String,
    pub detect_fps: u32,
    pub width: u32,
    pub height: u32,
    #[serde(rename = "loop", default)]
    pub loop_: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    pub detector: DetectorConfig,
    pub output: OutputConfig,
    #[serde(default)]
    pub supervision: SupervisionConfig,
    #[serde(default)]
    pub pipeline: PipelineConfig,
    #[serde(default)]
    pub metrics: MetricsConfig,
    #[serde(default)]
    pub index: IndexConfig,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub motion: MotionConfig,
    #[serde(default)]
    pub tracking: TrackingConfig,
    pub cameras: Vec<CameraConfig>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("cannot read config {}", path.display()))?;
        let config: Config = toml::from_str(&text)
            .with_context(|| format!("cannot parse config {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        self.detector.validate()?;
        self.output.validate()?;
        self.metrics.validate()?;
        self.index.validate()?;
        self.api.validate()?;
        self.motion.validate()?;
        self.tracking.validate()?;
        if self.api.enabled && !self.index.enabled {
            bail!(
                "api.enabled requires index.enabled = true so the API has a SQLite index to query"
            );
        }
        if self.cameras.is_empty() {
            bail!("at least one camera is required");
        }

        let mut ids = std::collections::HashSet::new();
        for camera in &self.cameras {
            if !is_safe_camera_id(&camera.id) {
                bail!("camera id {:?} must match [A-Za-z0-9_-]+", camera.id);
            }
            if !ids.insert(camera.id.as_str()) {
                bail!("duplicate camera id {:?}", camera.id);
            }
            if camera.uri.trim().is_empty() {
                bail!("camera {} has an empty uri", camera.id);
            }
            if camera.detect_fps == 0 {
                bail!("camera {} detect_fps must be positive", camera.id);
            }
            if camera.width == 0 || camera.height == 0 {
                bail!("camera {} width and height must be positive", camera.id);
            }
            if camera.loop_ && !camera.uri.starts_with("file://") {
                bail!("camera {} sets loop for a non-file uri", camera.id);
            }
        }
        Ok(())
    }
}

impl DetectorConfig {
    pub fn validate(&self) -> Result<()> {
        if !self.score_threshold.is_finite()
            || self.score_threshold <= 0.0
            || self.score_threshold > 1.0
        {
            bail!("detector.score_threshold must be in (0, 1]");
        }
        if self.shared_key.trim().is_empty() {
            bail!("detector.shared_key must not be empty");
        }
        if self.input_width == Some(0) || self.input_height == Some(0) {
            bail!("detector input dimensions must be positive");
        }
        if let Some(scale) = self.output_scale {
            if !scale.is_finite() || scale <= 0.0 {
                bail!("detector.output_scale must be a positive finite number");
            }
        }
        if let Some(order) = &self.output_order {
            parse_output_order(order)?;
        }
        if !self.model.is_file() {
            bail!(
                "detector.model is not a readable file: {}",
                self.model.display()
            );
        }
        if !self.labels.is_file() {
            bail!(
                "detector.labels is not a readable file: {}",
                self.labels.display()
            );
        }
        match self.backend {
            Backend::Edgetpu => {}
            Backend::Cpu => {
                if self.device.is_some() {
                    bail!("detector.device is only valid with backend = \"edgetpu\"");
                }
            }
        }
        Ok(())
    }
}

pub fn parse_output_order(value: &str) -> Result<[u32; 4]> {
    let parts: Vec<&str> = value.split(':').collect();
    if parts.len() != 4 {
        bail!("output_order must have four colon-separated indexes");
    }
    let mut order = [0u32; 4];
    let mut seen = [false; 4];
    for (slot, part) in order.iter_mut().zip(parts) {
        let index: u32 = part
            .parse()
            .with_context(|| format!("output_order value {part:?} is not an integer"))?;
        if index > 3 || seen[index as usize] {
            bail!("output_order must be a permutation of 0,1,2,3");
        }
        seen[index as usize] = true;
        *slot = index;
    }
    Ok(order)
}

pub fn is_safe_camera_id(value: &str) -> bool {
    is_safe_element_name(value)
}

fn is_safe_element_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(text: &str) -> OutputConfig {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn output_defaults_keep_counter_names_tiled_display_and_no_disk_limits() {
        let output = output("root = \"/tmp/out\"\njpeg_quality = 85\n");
        assert_eq!(output.naming, NamingMode::Counter);
        assert_eq!(output.display_mode, DisplayMode::Tiled);
        assert_eq!(output.display_columns, None);
        assert_eq!(output.max_files_per_camera, None);
        assert_eq!(output.retention_days, None);
        assert_eq!(output.cooldown_seconds, None);
        assert!(!output.metadata);
        assert!(output.label_filter.is_empty());
        assert!(!output.raw_frames);
        output.validate().unwrap();
    }

    #[test]
    fn metadata_parses_and_defaults_to_off() {
        let disabled = output("root = \"/tmp/out\"\njpeg_quality = 85\n");
        assert!(!disabled.metadata);
        disabled.validate().unwrap();

        let enabled = output("root = \"/tmp/out\"\njpeg_quality = 85\nmetadata = true\n");
        assert!(enabled.metadata);
        enabled.validate().unwrap();

        let invalid: Result<OutputConfig, _> =
            toml::from_str("root = \"/tmp/out\"\njpeg_quality = 85\nmetadata = \"yes\"\n");
        assert!(invalid.is_err());
    }

    #[test]
    fn label_filter_parses_and_rejects_empty_labels() {
        let empty = output("root = \"/tmp/out\"\njpeg_quality = 85\n");
        assert!(empty.label_filter.is_empty());
        empty.validate().unwrap();

        let filtered = output(
            "root = \"/tmp/out\"\njpeg_quality = 85\n\
             label_filter = [\"person\", \"car\"]\n",
        );
        assert_eq!(filtered.label_filter, vec!["person", "car"]);
        filtered.validate().unwrap();

        let invalid: Result<OutputConfig, _> =
            toml::from_str("root = \"/tmp/out\"\njpeg_quality = 85\nlabel_filter = \"person\"\n");
        assert!(invalid.is_err());

        let blank =
            output("root = \"/tmp/out\"\njpeg_quality = 85\nlabel_filter = [\"person\", \" \"]\n");
        assert!(blank.validate().is_err());
    }

    #[test]
    fn raw_frames_parses_and_defaults_to_off() {
        let disabled = output("root = \"/tmp/out\"\njpeg_quality = 85\n");
        assert!(!disabled.raw_frames);

        let enabled = output("root = \"/tmp/out\"\njpeg_quality = 85\nraw_frames = true\n");
        assert!(enabled.raw_frames);
        enabled.validate().unwrap();

        let invalid: Result<OutputConfig, _> =
            toml::from_str("root = \"/tmp/out\"\njpeg_quality = 85\nraw_frames = \"yes\"\n");
        assert!(invalid.is_err());
    }

    #[test]
    fn timestamp_naming_parses() {
        let output = output("root = \"/tmp/out\"\njpeg_quality = 85\nnaming = \"timestamp\"\n");
        assert_eq!(output.naming, NamingMode::Timestamp);
        output.validate().unwrap();
    }

    #[test]
    fn unknown_naming_is_rejected() {
        let result: Result<OutputConfig, _> =
            toml::from_str("root = \"/tmp/out\"\njpeg_quality = 85\nnaming = \"clock\"\n");
        assert!(result.is_err());
    }

    #[test]
    fn windows_display_mode_parses() {
        let output = output(
            "root = \"/tmp/out\"\njpeg_quality = 85\ndisplay = true\n\
             display_mode = \"windows\"\ndisplay_sink = \"ximagesink\"\n",
        );
        assert_eq!(output.display_mode, DisplayMode::Windows);
        output.validate().unwrap();
    }

    #[test]
    fn zero_disk_limits_are_rejected() {
        let max_files =
            output("root = \"/tmp/out\"\njpeg_quality = 85\nmax_files_per_camera = 0\n");
        assert!(max_files.validate().is_err());

        let retention = output("root = \"/tmp/out\"\njpeg_quality = 85\nretention_days = 0\n");
        assert!(retention.validate().is_err());

        let cooldown = output("root = \"/tmp/out\"\njpeg_quality = 85\ncooldown_seconds = 0\n");
        assert!(cooldown.validate().is_err());
    }

    #[test]
    fn zero_display_columns_are_rejected() {
        let output = output("root = \"/tmp/out\"\njpeg_quality = 85\ndisplay_columns = 0\n");
        assert!(output.validate().is_err());
    }

    #[test]
    fn supervision_stats_interval_defaults_to_sixty_seconds() {
        let supervision: SupervisionConfig = toml::from_str("").unwrap();
        assert_eq!(supervision.stall_timeout_seconds, 15);
        assert_eq!(supervision.stats_interval_seconds, 60);
        assert_eq!(SupervisionConfig::default().stats_interval_seconds, 60);
    }

    #[test]
    fn supervision_stats_interval_parses_and_zero_disables() {
        let custom: SupervisionConfig = toml::from_str("stats_interval_seconds = 30\n").unwrap();
        assert_eq!(custom.stats_interval_seconds, 30);

        let disabled: SupervisionConfig = toml::from_str("stats_interval_seconds = 0\n").unwrap();
        assert_eq!(disabled.stats_interval_seconds, 0);

        let invalid: Result<SupervisionConfig, _> =
            toml::from_str("stats_interval_seconds = \"often\"\n");
        assert!(invalid.is_err());

        let negative: Result<SupervisionConfig, _> =
            toml::from_str("stats_interval_seconds = -1\n");
        assert!(negative.is_err());
    }

    #[test]
    fn metrics_defaults_to_disabled_loopback_with_a_bounded_queue() {
        let metrics: MetricsConfig = toml::from_str("").unwrap();
        assert!(!metrics.enabled);
        assert_eq!(metrics.bind, "127.0.0.1:9100");
        assert_eq!(metrics.event_queue_capacity, 256);
        assert_eq!(metrics.bind_addr().unwrap().to_string(), "127.0.0.1:9100");
        let defaults = MetricsConfig::default();
        assert!(!defaults.enabled);
        assert_eq!(defaults.bind, "127.0.0.1:9100");
        assert_eq!(defaults.event_queue_capacity, 256);
        defaults.validate().unwrap();
    }

    #[test]
    fn metrics_config_parses_and_validates_bind_and_capacity() {
        let custom: MetricsConfig =
            toml::from_str("enabled = true\nbind = \"0.0.0.0:9200\"\nevent_queue_capacity = 32\n")
                .unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.bind, "0.0.0.0:9200");
        assert_eq!(custom.event_queue_capacity, 32);
        custom.validate().unwrap();

        let zero_capacity: MetricsConfig = toml::from_str("event_queue_capacity = 0\n").unwrap();
        assert!(zero_capacity.validate().is_err());

        let bad_bind: MetricsConfig = toml::from_str("bind = \"not-an-address\"\n").unwrap();
        assert!(bad_bind.validate().is_err());

        let bad_type: Result<MetricsConfig, _> = toml::from_str("enabled = \"yes\"\n");
        assert!(bad_type.is_err());

        let negative: Result<MetricsConfig, _> = toml::from_str("event_queue_capacity = -1\n");
        assert!(negative.is_err());
    }

    #[test]
    fn api_defaults_to_disabled_loopback_with_bounded_limits() {
        let api: ApiConfig = toml::from_str("").unwrap();
        assert!(!api.enabled);
        assert_eq!(api.bind, "127.0.0.1:8080");
        assert_eq!(api.max_connections, 16);
        assert_eq!(api.request_timeout_ms, 2000);
        assert_eq!(api.default_limit, 50);
        assert_eq!(api.max_limit, 200);
        assert!(!api.serve_images);
        assert!(!api.serve_ui);
        assert_eq!(api.bind_addr().unwrap().to_string(), "127.0.0.1:8080");
        let defaults = ApiConfig::default();
        assert!(!defaults.enabled);
        assert_eq!(defaults.bind, "127.0.0.1:8080");
        assert_eq!(defaults.max_connections, 16);
        assert_eq!(defaults.request_timeout_ms, 2000);
        assert_eq!(defaults.default_limit, 50);
        assert_eq!(defaults.max_limit, 200);
        assert!(!defaults.serve_images);
        assert!(!defaults.serve_ui);
        defaults.validate().unwrap();
    }

    #[test]
    fn api_serve_images_parses_and_defaults_to_off() {
        let disabled: ApiConfig = toml::from_str("").unwrap();
        assert!(!disabled.serve_images);
        disabled.validate().unwrap();

        let enabled: ApiConfig = toml::from_str("serve_images = true\n").unwrap();
        assert!(enabled.serve_images);
        enabled.validate().unwrap();

        let bad_type: Result<ApiConfig, _> = toml::from_str("serve_images = \"yes\"\n");
        assert!(bad_type.is_err());
    }

    #[test]
    fn api_serve_ui_parses_defaults_off_and_requires_enabled_api() {
        let disabled: ApiConfig = toml::from_str("").unwrap();
        assert!(!disabled.serve_ui);
        disabled.validate().unwrap();

        let enabled: ApiConfig =
            toml::from_str("enabled = true\nbind = \"127.0.0.1:0\"\nserve_ui = true\n").unwrap();
        assert!(enabled.serve_ui);
        enabled.validate().unwrap();

        let without_api: ApiConfig = toml::from_str("serve_ui = true\n").unwrap();
        let error = without_api.validate().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("api.serve_ui requires api.enabled"),
            "{error:#}"
        );

        let bad_type: Result<ApiConfig, _> = toml::from_str("serve_ui = \"yes\"\n");
        assert!(bad_type.is_err());
    }

    #[test]
    fn api_config_parses_and_validates_bind_limits_and_timeouts() {
        let custom: ApiConfig = toml::from_str(
            "enabled = true\n\
             bind = \"127.0.0.1:0\"\n\
             max_connections = 4\n\
             request_timeout_ms = 500\n\
             default_limit = 10\n\
             max_limit = 20\n",
        )
        .unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.bind, "127.0.0.1:0");
        assert_eq!(custom.max_connections, 4);
        assert_eq!(custom.request_timeout_ms, 500);
        assert_eq!(custom.default_limit, 10);
        assert_eq!(custom.max_limit, 20);
        custom.validate().unwrap();

        let bad_bind: ApiConfig = toml::from_str("bind = \"localhost\"\n").unwrap();
        assert!(bad_bind.validate().is_err());

        let zero_connections: ApiConfig = toml::from_str("max_connections = 0\n").unwrap();
        assert!(zero_connections.validate().is_err());

        let too_many_connections: ApiConfig = toml::from_str("max_connections = 257\n").unwrap();
        assert!(too_many_connections.validate().is_err());

        let zero_timeout: ApiConfig = toml::from_str("request_timeout_ms = 0\n").unwrap();
        assert!(zero_timeout.validate().is_err());

        let huge_timeout: ApiConfig = toml::from_str("request_timeout_ms = 60001\n").unwrap();
        assert!(huge_timeout.validate().is_err());

        let zero_limit: ApiConfig = toml::from_str("default_limit = 0\n").unwrap();
        assert!(zero_limit.validate().is_err());

        let zero_max_limit: ApiConfig =
            toml::from_str("default_limit = 1\nmax_limit = 0\n").unwrap();
        assert!(zero_max_limit.validate().is_err());

        let default_above_max: ApiConfig =
            toml::from_str("default_limit = 50\nmax_limit = 20\n").unwrap();
        assert!(default_above_max.validate().is_err());

        let too_large_max: ApiConfig = toml::from_str("max_limit = 1001\n").unwrap();
        assert!(too_large_max.validate().is_err());

        let bad_type: Result<ApiConfig, _> = toml::from_str("enabled = \"yes\"\n");
        assert!(bad_type.is_err());

        let negative: Result<ApiConfig, _> = toml::from_str("max_connections = -1\n");
        assert!(negative.is_err());
    }

    #[test]
    fn index_defaults_to_disabled_with_a_default_path() {
        let index: IndexConfig = toml::from_str("").unwrap();
        assert!(!index.enabled);
        assert_eq!(index.path, PathBuf::from(DEFAULT_INDEX_PATH));
        index.validate().unwrap();
        let defaults = IndexConfig::default();
        assert!(!defaults.enabled);
        assert_eq!(defaults.path, PathBuf::from(DEFAULT_INDEX_PATH));
        defaults.validate().unwrap();
    }

    #[test]
    fn index_config_parses_and_validates_path_and_types() {
        let custom: IndexConfig =
            toml::from_str("enabled = true\npath = \"/tmp/state/pharus.db\"\n").unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.path, PathBuf::from("/tmp/state/pharus.db"));
        custom.validate().unwrap();

        let empty = IndexConfig {
            enabled: true,
            path: PathBuf::new(),
        };
        assert!(empty.validate().is_err());

        let directory = tempfile::tempdir().unwrap();
        let directory_path = IndexConfig {
            enabled: true,
            path: directory.path().to_path_buf(),
        };
        let error = directory_path.validate().unwrap_err();
        assert!(error.to_string().contains("directory"), "{error:#}");

        let bad_type: Result<IndexConfig, _> = toml::from_str("enabled = \"yes\"\n");
        assert!(bad_type.is_err());
    }

    #[test]
    fn motion_defaults_to_disabled_with_bounded_analysis_settings() {
        let motion = MotionConfig::default();
        assert!(!motion.enabled);
        assert_eq!(motion.analysis_width, DEFAULT_MOTION_WIDTH);
        assert_eq!(motion.analysis_height, DEFAULT_MOTION_HEIGHT);
        assert_eq!(motion.pixel_threshold, DEFAULT_MOTION_PIXEL_THRESHOLD);
        assert_eq!(motion.min_changed_ratio, DEFAULT_MOTION_MIN_CHANGED_RATIO);
        assert_eq!(motion.hold_seconds, DEFAULT_MOTION_HOLD_SECONDS);
        assert_eq!(
            motion.evaluation_interval_ms,
            DEFAULT_MOTION_EVALUATION_INTERVAL_MS
        );
        motion.validate().unwrap();

        let parsed: MotionConfig = toml::from_str("").unwrap();
        assert_eq!(parsed, motion);
    }

    #[test]
    fn motion_config_parses_and_validates_ranges_and_types() {
        let custom: MotionConfig = toml::from_str(
            "enabled = true\n\
             analysis_width = 32\n\
             analysis_height = 24\n\
             pixel_threshold = 12\n\
             min_changed_ratio = 0.05\n\
             hold_seconds = 1.5\n\
             evaluation_interval_ms = 250\n",
        )
        .unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.analysis_width, 32);
        assert_eq!(custom.analysis_height, 24);
        assert_eq!(custom.pixel_threshold, 12);
        assert_eq!(custom.min_changed_ratio, 0.05);
        assert_eq!(custom.hold_seconds, 1.5);
        assert_eq!(custom.evaluation_interval_ms, 250);
        custom.validate().unwrap();

        for invalid in [
            "analysis_width = 7\n",
            "analysis_width = 321\n",
            "analysis_height = 7\n",
            "analysis_height = 321\n",
            "pixel_threshold = 0\n",
            "pixel_threshold = 256\n",
            "min_changed_ratio = -0.1\n",
            "min_changed_ratio = 1.1\n",
            "min_changed_ratio = nan\n",
            "hold_seconds = -1\n",
            "hold_seconds = 301\n",
            "hold_seconds = inf\n",
            "evaluation_interval_ms = 60001\n",
        ] {
            let config: MotionConfig = toml::from_str(invalid)
                .unwrap_or_else(|error| panic!("cannot parse {invalid:?}: {error}"));
            assert!(
                config.validate().is_err(),
                "{invalid:?} unexpectedly validated"
            );
        }

        let bad_type: Result<MotionConfig, _> = toml::from_str("enabled = \"yes\"\n");
        assert!(bad_type.is_err());
        let negative: Result<MotionConfig, _> = toml::from_str("evaluation_interval_ms = -1\n");
        assert!(negative.is_err());
    }

    #[test]
    fn tracking_defaults_to_disabled_with_bounded_matching_settings() {
        let tracking = TrackingConfig::default();
        assert!(!tracking.enabled);
        assert_eq!(tracking.iou_threshold, DEFAULT_TRACKING_IOU_THRESHOLD);
        assert_eq!(tracking.max_age, DEFAULT_TRACKING_MAX_AGE);
        assert_eq!(tracking.min_hits, DEFAULT_TRACKING_MIN_HITS);
        assert_eq!(tracking.max_tracks, DEFAULT_TRACKING_MAX_TRACKS);
        tracking.validate().unwrap();

        let parsed: TrackingConfig = toml::from_str("").unwrap();
        assert_eq!(parsed, tracking);
    }

    #[test]
    fn tracking_config_parses_and_validates_ranges_and_types() {
        let custom: TrackingConfig = toml::from_str(
            "enabled = true\n\
             iou_threshold = 0.5\n\
             max_age = 10\n\
             min_hits = 3\n\
             max_tracks = 32\n",
        )
        .unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.iou_threshold, 0.5);
        assert_eq!(custom.max_age, 10);
        assert_eq!(custom.min_hits, 3);
        assert_eq!(custom.max_tracks, 32);
        custom.validate().unwrap();

        for invalid in [
            "iou_threshold = 0.0\n",
            "iou_threshold = -0.1\n",
            "iou_threshold = 1.1\n",
            "iou_threshold = nan\n",
            "max_age = 1001\n",
            "min_hits = 0\n",
            "min_hits = 1001\n",
            "max_tracks = 0\n",
            "max_tracks = 1025\n",
        ] {
            let config: TrackingConfig = toml::from_str(invalid)
                .unwrap_or_else(|error| panic!("cannot parse {invalid:?}: {error}"));
            assert!(
                config.validate().is_err(),
                "{invalid:?} unexpectedly validated"
            );
        }

        let zero_age: TrackingConfig = toml::from_str("max_age = 0\n").unwrap();
        assert_eq!(zero_age.max_age, 0);
        zero_age.validate().unwrap();

        let bad_type: Result<TrackingConfig, _> = toml::from_str("enabled = \"yes\"\n");
        assert!(bad_type.is_err());
        let negative: Result<TrackingConfig, _> = toml::from_str("max_age = -1\n");
        assert!(negative.is_err());
    }

    #[test]
    fn full_config_without_index_or_metrics_uses_defaults_and_validates_sections() {
        let directory = tempfile::tempdir().unwrap();
        let model = directory.path().join("model.tflite");
        let labels = directory.path().join("labels.txt");
        fs::write(&model, b"model").unwrap();
        fs::write(&labels, b"person\n").unwrap();
        let base = |extra: &str| {
            format!(
                r#"
[detector]
backend = "cpu"
model = "{}"
labels = "{}"
score_threshold = 0.5

[output]
root = "{}"
jpeg_quality = 85
{extra}

[[cameras]]
id = "cam0"
uri = "file:///tmp/clip.mp4"
detect_fps = 2
width = 320
height = 240
"#,
                model.display(),
                labels.display(),
                directory.path().join("out").display()
            )
        };
        let config: Config = toml::from_str(&base("")).unwrap();
        assert!(!config.metrics.enabled);
        assert_eq!(config.metrics.bind, "127.0.0.1:9100");
        assert_eq!(config.metrics.event_queue_capacity, 256);
        assert!(!config.index.enabled);
        assert_eq!(config.index.path, PathBuf::from(DEFAULT_INDEX_PATH));
        assert!(!config.api.enabled);
        assert_eq!(config.api.bind, "127.0.0.1:8080");
        assert_eq!(config.api.max_connections, 16);
        assert_eq!(config.api.request_timeout_ms, 2000);
        assert_eq!(config.api.default_limit, 50);
        assert_eq!(config.api.max_limit, 200);
        assert!(!config.api.serve_images);
        assert!(!config.api.serve_ui);
        assert!(!config.motion.enabled);
        assert_eq!(config.motion, MotionConfig::default());
        assert!(!config.tracking.enabled);
        assert_eq!(config.tracking, TrackingConfig::default());
        config.validate().unwrap();

        let motion_enabled: Config = toml::from_str(&base(
            "[motion]\nenabled = true\nanalysis_width = 32\nanalysis_height = 24\n",
        ))
        .unwrap();
        assert!(motion_enabled.motion.enabled);
        assert_eq!(motion_enabled.motion.analysis_width, 32);
        motion_enabled.validate().unwrap();

        let bad_motion: Config =
            toml::from_str(&base("[motion]\nenabled = true\npixel_threshold = 300\n")).unwrap();
        assert!(bad_motion.validate().is_err());

        let tracking_enabled: Config = toml::from_str(&base(
            "[tracking]\nenabled = true\niou_threshold = 0.4\nmax_age = 7\n\
             min_hits = 2\nmax_tracks = 16\n",
        ))
        .unwrap();
        assert!(tracking_enabled.tracking.enabled);
        assert_eq!(tracking_enabled.tracking.iou_threshold, 0.4);
        assert_eq!(tracking_enabled.tracking.max_age, 7);
        assert_eq!(tracking_enabled.tracking.min_hits, 2);
        assert_eq!(tracking_enabled.tracking.max_tracks, 16);
        tracking_enabled.validate().unwrap();

        let bad_tracking: Config =
            toml::from_str(&base("[tracking]\nenabled = true\niou_threshold = 2.0\n")).unwrap();
        assert!(bad_tracking.validate().is_err());

        let indexed: Config = toml::from_str(&base(
            "[index]\nenabled = true\npath = \"/tmp/pharus-test-index.sqlite3\"\n",
        ))
        .unwrap();
        assert!(indexed.index.enabled);
        assert_eq!(
            indexed.index.path,
            PathBuf::from("/tmp/pharus-test-index.sqlite3")
        );
        indexed.validate().unwrap();

        let enabled: Config = toml::from_str(&base(
            "[metrics]\nenabled = true\nbind = \"127.0.0.1:0\"\nevent_queue_capacity = 8\n",
        ))
        .unwrap();
        assert!(enabled.metrics.enabled);
        assert_eq!(enabled.metrics.event_queue_capacity, 8);
        enabled.validate().unwrap();

        let bad_bind: Config =
            toml::from_str(&base("[metrics]\nenabled = true\nbind = \"localhost\"\n")).unwrap();
        assert!(bad_bind.validate().is_err());

        let api_without_index: Config =
            toml::from_str(&base("[api]\nenabled = true\nbind = \"127.0.0.1:0\"\n")).unwrap();
        let error = api_without_index.validate().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("api.enabled requires index.enabled"),
            "{error:#}"
        );

        let api_with_index: Config = toml::from_str(&base(
            "[index]\nenabled = true\npath = \"/tmp/pharus-test-index.sqlite3\"\n\
             [api]\nenabled = true\nbind = \"127.0.0.1:0\"\n",
        ))
        .unwrap();
        assert!(api_with_index.api.enabled);
        api_with_index.validate().unwrap();

        let bad_api_bind: Config = toml::from_str(&base(
            "[index]\nenabled = true\npath = \"/tmp/pharus-test-index.sqlite3\"\n\
             [api]\nenabled = true\nbind = \"127.0.0.1\"\n",
        ))
        .unwrap();
        assert!(bad_api_bind.validate().is_err());

        let bad_api_limits: Config = toml::from_str(&base(
            "[index]\nenabled = true\npath = \"/tmp/pharus-test-index.sqlite3\"\n\
             [api]\nenabled = true\ndefault_limit = 300\nmax_limit = 200\n",
        ))
        .unwrap();
        assert!(bad_api_limits.validate().is_err());

        let api_with_images: Config = toml::from_str(&base(
            "[index]\nenabled = true\npath = \"/tmp/pharus-test-index.sqlite3\"\n\
             [api]\nenabled = true\nbind = \"127.0.0.1:0\"\nserve_images = true\n",
        ))
        .unwrap();
        assert!(api_with_images.api.serve_images);
        api_with_images.validate().unwrap();

        let api_with_ui: Config = toml::from_str(&base(
            "[index]\nenabled = true\npath = \"/tmp/pharus-test-index.sqlite3\"\n\
             [api]\nenabled = true\nbind = \"127.0.0.1:0\"\nserve_ui = true\n",
        ))
        .unwrap();
        assert!(api_with_ui.api.serve_ui);
        api_with_ui.validate().unwrap();

        let api_ui_without_api: Config =
            toml::from_str(&base("[index]\nenabled = true\n[api]\nserve_ui = true\n")).unwrap();
        let error = api_ui_without_api.validate().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("api.serve_ui requires api.enabled"),
            "{error:#}"
        );
    }

    #[test]
    fn example_configs_parse_with_default_api_options() {
        let directory = tempfile::tempdir().unwrap();
        let model = directory.path().join("model.tflite");
        let labels = directory.path().join("labels.txt");
        fs::write(&model, b"model").unwrap();
        fs::write(&labels, b"person\n").unwrap();
        for name in [
            "pharus.demo-cpu.example.toml",
            "pharus.coral-usb.example.toml",
            "pharus.coral-rtsp-demo.example.toml",
            "pharus.rtsp-demo.example.toml",
            "pharus.yolov5.example.toml",
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("config")
                .join(name);
            let text = fs::read_to_string(&path).unwrap();
            let mut config: Config = toml::from_str(&text)
                .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()));
            assert!(!config.api.enabled, "{name}");
            assert_eq!(config.api.bind, DEFAULT_API_BIND, "{name}");
            assert_eq!(
                config.api.max_connections, DEFAULT_API_MAX_CONNECTIONS,
                "{name}"
            );
            assert_eq!(
                config.api.request_timeout_ms, DEFAULT_API_REQUEST_TIMEOUT_MS,
                "{name}"
            );
            assert_eq!(
                config.api.default_limit, DEFAULT_API_DEFAULT_LIMIT,
                "{name}"
            );
            assert_eq!(config.api.max_limit, DEFAULT_API_MAX_LIMIT, "{name}");
            assert!(!config.api.serve_images, "{name}");
            assert!(!config.api.serve_ui, "{name}");
            assert!(!config.metrics.enabled, "{name}");
            assert!(!config.index.enabled, "{name}");
            assert!(!config.motion.enabled, "{name}");
            assert_eq!(config.motion, MotionConfig::default(), "{name}");
            assert!(!config.tracking.enabled, "{name}");
            assert_eq!(config.tracking, TrackingConfig::default(), "{name}");
            config.detector.model = model.clone();
            config.detector.labels = labels.clone();
            config.validate().unwrap();
        }
    }
}
