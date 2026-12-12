pub mod camera;
pub mod config;
pub mod model;
pub mod pipeline;

pub use camera::{spawn_camera, CameraTask};
pub use config::{
    Backend, CameraConfig, Config, DetectorConfig, Device, OutputConfig, PipelineConfig,
    SupervisionConfig,
};
pub use model::{resolve_detector, Dequantization, ResolvedDetector, TensorType, TfLiteModelInfo};
pub use pipeline::{next_free_index, quote_gst, render_pipeline, OutputSpec, PipelineRunner};
