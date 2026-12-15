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
