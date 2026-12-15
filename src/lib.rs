pub mod api;
pub mod camera;
pub mod config;
pub mod display;
pub mod events;
pub mod index;
pub mod metadata;
pub mod metrics;
pub mod model;
pub mod motion;
pub mod pipeline;
pub mod score_gate;
pub mod stats;
pub mod tracking;
pub mod ui;

pub use api::{ApiServer, MAX_API_CURSOR_BYTES, MAX_API_OFFSET};
pub use camera::{
    spawn_camera, spawn_camera_with_options, spawn_camera_with_options_and_index,
    spawn_camera_with_stats, CameraRuntimeOptions, CameraTask, DEFAULT_STATS_INTERVAL,
    METRICS_SAMPLE_INTERVAL,
};
pub use config::{
    ApiConfig, Backend, CameraConfig, Config, DetectorConfig, Device, DisplayMode, IndexConfig,
    MetricsConfig, MotionConfig, NamingMode, OutputConfig, PipelineConfig, SupervisionConfig,
    TrackingConfig, DEFAULT_API_BIND, DEFAULT_API_DEFAULT_LIMIT, DEFAULT_API_MAX_CONNECTIONS,
    DEFAULT_API_MAX_LIMIT, DEFAULT_API_REQUEST_TIMEOUT_MS, DEFAULT_EVENT_QUEUE_CAPACITY,
    DEFAULT_INDEX_PATH, DEFAULT_METRICS_BIND, DEFAULT_MOTION_EVALUATION_INTERVAL_MS,
    DEFAULT_MOTION_HEIGHT, DEFAULT_MOTION_HOLD_SECONDS, DEFAULT_MOTION_MIN_CHANGED_RATIO,
    DEFAULT_MOTION_PIXEL_THRESHOLD, DEFAULT_MOTION_WIDTH, DEFAULT_STATS_INTERVAL_SECONDS,
    DEFAULT_TRACKING_IOU_THRESHOLD, DEFAULT_TRACKING_MAX_AGE, DEFAULT_TRACKING_MAX_TRACKS,
    DEFAULT_TRACKING_MIN_HITS, MAX_API_CONNECTIONS, MAX_API_LIMIT, MAX_API_REQUEST_TIMEOUT_MS,
    MAX_MOTION_DIMENSION, MAX_MOTION_EVALUATION_INTERVAL_MS, MAX_MOTION_HOLD_SECONDS,
    MAX_MOTION_PIXEL_THRESHOLD, MAX_TRACKING_MAX_AGE, MAX_TRACKING_MAX_TRACKS,
    MAX_TRACKING_MIN_HITS, MIN_MOTION_DIMENSION, MIN_MOTION_PIXEL_THRESHOLD,
};
pub use display::{render_display_pipeline, DisplayPipeline, TileLayout};
pub use events::{
    event_channel, CameraState, DaemonEvent, EventConsumer, EventCounterHandle,
    EventCountersSnapshot, EventPublisher, EventReceiver, EventSendError, FrameRejectReason,
};
pub use index::{
    CameraSummary, FrameCursor, FrameDetail, FrameFile, FramePage, FrameQuery, FrameSummary,
    IndexCountersSnapshot, IndexHandle, IndexService, IndexedFrame, SqliteIndex,
    INDEX_QUEUE_CAPACITY,
};
pub use metadata::{
    requires_detection_filter, supports_detection_decoder, validate_index_detector,
    validate_label_filter_detector, validate_metadata_detector, validate_tracking_detector,
    write_metadata_sidecar, BoxMetadata, Detection, DetectionQueue, FrameMetadata, LabelFilter,
    MetadataCollector, MetadataDecoder, NormalizedBox,
};
pub use metrics::{
    format_prometheus, ApiMetrics, ApiMetricsSnapshot, ApiRequestMetric, ApiRoute, ApiStatus,
    CameraMetrics, MetricsServer, MetricsSnapshot, MetricsStore,
};
pub use model::{resolve_detector, Dequantization, ResolvedDetector, TensorType, TfLiteModelInfo};
pub use motion::{
    downsample_rgb_to_luma, motion_gate_available, register_motion_elements, register_motion_gate,
    rgb_stride, MotionDecision, MotionDetector, MOTION_GATE_ELEMENT, MOTION_GATE_NAME,
};
pub use pipeline::{
    format_utc_timestamp, metadata_sidecar_path, next_free_index, nnstreamer_available,
    parse_frame_name, parse_raw_frame_name, parse_timestamped_frame_name, prune_camera_dir,
    prune_camera_dir_collect, quote_gst, raw_frame_path, remove_pending_frames, rename_saved_frame,
    rename_to_counter, rename_to_counter_pair, rename_to_timestamped, rename_to_timestamped_pair,
    render_pipeline, render_pipeline_with_features, render_pipeline_with_features_and_motion,
    render_pipeline_with_features_and_motion_and_tracking, render_pipeline_with_stats, saved_frame,
    timestamped_frame_name, timestamped_frame_path, unique_timestamped_frame_path, unix_time_ns,
    DisplayTarget, FrameName, OutputSpec, PipelineEvent, PipelineRunner, SavedFrame,
};
pub use score_gate::{register_score_gate, SCORE_GATE_ELEMENT, SCORE_GATE_NAME};
pub use stats::{CameraStats, DetectionTotals, MotionTotals, StatsSample, StatsTracker};
pub use tracking::{
    normalized_iou, FrameTracking, ObjectTracker, TrackEndReason, TrackEvent, TrackEventKind,
    TrackObservation, TrackState, TrackingTotals,
};
