pub mod camera;
pub mod config;
pub mod display;
pub mod metadata;
pub mod model;
pub mod pipeline;
pub mod stats;

pub use camera::{spawn_camera, spawn_camera_with_stats, CameraTask, DEFAULT_STATS_INTERVAL};
pub use config::{
    Backend, CameraConfig, Config, DetectorConfig, Device, DisplayMode, NamingMode, OutputConfig,
    PipelineConfig, SupervisionConfig, DEFAULT_STATS_INTERVAL_SECONDS,
};
pub use display::{render_display_pipeline, DisplayPipeline, TileLayout};
pub use metadata::{
    supports_detection_decoder, validate_label_filter_detector, validate_metadata_detector,
    write_metadata_sidecar, BoxMetadata, Detection, DetectionQueue, FrameMetadata, LabelFilter,
    MetadataCollector, MetadataDecoder, NormalizedBox,
};
pub use model::{resolve_detector, Dequantization, ResolvedDetector, TensorType, TfLiteModelInfo};
pub use pipeline::{
    format_utc_timestamp, metadata_sidecar_path, next_free_index, nnstreamer_available,
    parse_frame_name, parse_raw_frame_name, parse_timestamped_frame_name, prune_camera_dir,
    quote_gst, raw_frame_path, remove_pending_frames, rename_saved_frame, rename_to_counter,
    rename_to_counter_pair, rename_to_timestamped, rename_to_timestamped_pair, render_pipeline,
    render_pipeline_with_stats, saved_frame, timestamped_frame_name, timestamped_frame_path,
    unique_timestamped_frame_path, unix_time_ns, DisplayTarget, FrameName, OutputSpec,
    PipelineEvent, PipelineRunner, SavedFrame,
};
pub use stats::{CameraStats, DetectionTotals, StatsSample, StatsTracker};
