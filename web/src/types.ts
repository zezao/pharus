export interface Health {
  status: string;
  version: string;
  frames: number;
  detections: number;
}

export interface CameraSummary {
  camera_id: string;
  frame_count: number;
  latest_timestamp: string;
  latest_timestamp_unix_ns: number;
}

export interface CamerasResponse {
  cameras: CameraSummary[];
}

export interface LabelsResponse {
  labels: string[];
}

export interface BoxMetadata {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface NormalizedBox {
  xmin: number;
  ymin: number;
  xmax: number;
  ymax: number;
}

export interface Detection {
  label: string;
  class_id: number;
  score: number;
  box: BoxMetadata;
  normalized_box: NormalizedBox;
}

export interface FrameSummary {
  id: number;
  camera_id: string;
  filename: string;
  raw_filename: string | null;
  timestamp: string;
  timestamp_unix_ns: number;
  width: number;
  height: number;
  detection_count: number;
}

export interface FrameList {
  frames: FrameSummary[];
  limit: number;
  offset: number;
  count: number;
  has_more: boolean;
  next_cursor: string | null;
  total?: number | null;
}

export interface FrameNeighbors {
  id: number;
  in_result: boolean;
  position: number | null;
  total: number;
  previous: FrameSummary | null;
  next: FrameSummary | null;
}

export interface FrameDetail {
  id: number;
  camera_id: string;
  filename: string;
  raw_filename: string | null;
  timestamp: string;
  timestamp_unix_ns: number;
  width: number;
  height: number;
  detections: Detection[];
}

export interface DetectorConfig {
  backend: string;
  device: string | null;
  model: string;
  labels: string;
  score_threshold: number;
  shared_key: string;
  input_width: number | null;
  input_height: number | null;
  decoder_mode: string | null;
  output_order: string | null;
  output_type: string | null;
  output_scale: number | null;
  output_zero_point: number | null;
  decoder_option3: string | null;
  gate_score_tensor: number | null;
  gate: boolean | null;
}

export interface OutputConfig {
  root: string;
  jpeg_quality: number;
  naming: string;
  display: boolean;
  display_mode: string;
  display_sink: string;
  display_columns: number | null;
  max_files_per_camera: number | null;
  retention_days: number | null;
  cooldown_seconds: number | null;
  metadata: boolean;
  label_filter: string[];
  raw_frames: boolean;
}

export interface SupervisionConfig {
  stall_timeout_seconds: number;
  stats_interval_seconds: number;
}

export interface PipelineConfig {
  compositor_latency_ms: number;
}

export interface MotionConfig {
  enabled: boolean;
  analysis_width: number;
  analysis_height: number;
  pixel_threshold: number;
  min_changed_ratio: number;
  hold_seconds: number;
  evaluation_interval_ms: number;
}

export interface TrackingConfig {
  enabled: boolean;
  iou_threshold: number;
  max_age: number;
  min_hits: number;
  max_tracks: number;
}

export interface MetricsConfig {
  enabled: boolean;
  bind: string;
  event_queue_capacity: number;
}

export interface IndexConfig {
  enabled: boolean;
  path: string;
}

export interface ApiConfig {
  enabled: boolean;
  bind: string;
  max_connections: number;
  request_timeout_ms: number;
  default_limit: number;
  max_limit: number;
  serve_images: boolean;
  serve_ui: boolean;
}

export interface CameraConfig {
  id: string;
  uri: string;
  detect_fps: number;
  width: number;
  height: number;
  loop: boolean;
}

export interface PharusConfig {
  detector: DetectorConfig;
  output: OutputConfig;
  supervision: SupervisionConfig;
  pipeline: PipelineConfig;
  metrics: MetricsConfig;
  index: IndexConfig;
  api: ApiConfig;
  motion: MotionConfig;
  tracking: TrackingConfig;
  cameras: CameraConfig[];
}

export interface ConfigResponse {
  config: PharusConfig;
}
