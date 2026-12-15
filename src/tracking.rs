use std::collections::BTreeMap;

use anyhow::Result;

use crate::config::TrackingConfig;
use crate::metadata::{Detection, NormalizedBox};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackState {
    Tentative,
    Confirmed,
    Lost,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackEventKind {
    Started,
    Updated,
    Confirmed,
    Lost,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackEndReason {
    Timeout,
    Unconfirmed,
    Reset,
    Stopped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackEvent {
    pub track_id: u64,
    pub kind: TrackEventKind,
    pub state: TrackState,
    pub pts_ns: u64,
    pub label: String,
    pub class_id: u32,
    pub hits: u32,
    pub missed: u32,
    pub detection: Option<Detection>,
    pub best_detection: Detection,
    pub best_pts_ns: u64,
    pub reason: Option<TrackEndReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackObservation {
    pub detection_index: usize,
    pub track_id: u64,
    pub state: TrackState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameTracking {
    pub frame_index: u64,
    pub pts_ns: u64,
    pub observations: Vec<TrackObservation>,
    pub events: Vec<TrackEvent>,
}

impl FrameTracking {
    fn empty(frame_index: u64, pts_ns: u64) -> Self {
        Self {
            frame_index,
            pts_ns,
            observations: Vec::new(),
            events: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrackingTotals {
    pub active: u64,
    pub started: u64,
    pub ended: u64,
    pub dropped: u64,
}

struct Track {
    id: u64,
    label: String,
    class_id: u32,
    state: TrackState,
    hits: u32,
    missed: u32,
    last_detection: Detection,
    best_detection: Detection,
    best_pts_ns: u64,
}

impl Track {
    fn event(
        &self,
        kind: TrackEventKind,
        pts_ns: u64,
        detection: Option<Detection>,
        reason: Option<TrackEndReason>,
    ) -> TrackEvent {
        TrackEvent {
            track_id: self.id,
            kind,
            state: self.state,
            pts_ns,
            label: self.label.clone(),
            class_id: self.class_id,
            hits: self.hits,
            missed: self.missed,
            detection,
            best_detection: self.best_detection.clone(),
            best_pts_ns: self.best_pts_ns,
            reason,
        }
    }
}

struct Candidate {
    iou: f64,
    score: f32,
    track_id: u64,
    detection_index: usize,
}

pub struct ObjectTracker {
    config: TrackingConfig,
    tracks: BTreeMap<u64, Track>,
    next_id: u64,
    last_pts_ns: Option<u64>,
    frame_index: u64,
    started: u64,
    ended: u64,
    dropped: u64,
}

impl ObjectTracker {
    pub fn new(config: TrackingConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            tracks: BTreeMap::new(),
            next_id: 1,
            last_pts_ns: None,
            frame_index: 0,
            started: 0,
            ended: 0,
            dropped: 0,
        })
    }

    pub fn config(&self) -> &TrackingConfig {
        &self.config
    }

    pub fn totals(&self) -> TrackingTotals {
        TrackingTotals {
            active: self.tracks.len() as u64,
            started: self.started,
            ended: self.ended,
            dropped: self.dropped,
        }
    }

    pub fn active_track_ids(&self) -> Vec<u64> {
        self.tracks.keys().copied().collect()
    }

    pub fn observe_frame(&mut self, pts_ns: u64, detections: &[Detection]) -> FrameTracking {
        if !self.config.enabled {
            return FrameTracking::empty(self.frame_index, pts_ns);
        }
        self.frame_index = self.frame_index.saturating_add(1);
        let mut events = Vec::new();
        if self.last_pts_ns.is_some_and(|last| pts_ns < last) {
            events.extend(self.end_all(TrackEndReason::Reset, pts_ns));
        }
        self.last_pts_ns = Some(pts_ns);

        let mut matched_tracks: BTreeMap<u64, usize> = BTreeMap::new();
        let mut matched_detections: Vec<Option<u64>> = vec![None; detections.len()];
        let mut candidates = Vec::new();
        for track in self.tracks.values() {
            for (detection_index, detection) in detections.iter().enumerate() {
                if track.class_id != detection.class_id {
                    continue;
                }
                let iou = normalized_iou(
                    &track.last_detection.normalized_box,
                    &detection.normalized_box,
                );
                if iou >= self.config.iou_threshold {
                    candidates.push(Candidate {
                        iou,
                        score: detection.score,
                        track_id: track.id,
                        detection_index,
                    });
                }
            }
        }
        candidates.sort_by(|left, right| {
            right
                .iou
                .total_cmp(&left.iou)
                .then_with(|| right.score.total_cmp(&left.score))
                .then_with(|| left.track_id.cmp(&right.track_id))
                .then_with(|| left.detection_index.cmp(&right.detection_index))
        });
        for candidate in candidates {
            if matched_tracks.contains_key(&candidate.track_id)
                || matched_detections[candidate.detection_index].is_some()
            {
                continue;
            }
            matched_tracks.insert(candidate.track_id, candidate.detection_index);
            matched_detections[candidate.detection_index] = Some(candidate.track_id);
        }

        let mut observations = Vec::new();
        let track_ids: Vec<u64> = self.tracks.keys().copied().collect();
        for track_id in track_ids {
            if let Some(detection_index) = matched_tracks.get(&track_id).copied() {
                let detection = &detections[detection_index];
                let track = self
                    .tracks
                    .get_mut(&track_id)
                    .expect("matched track must still exist");
                let previous_state = track.state;
                track.missed = 0;
                track.hits = track.hits.saturating_add(1);
                track.label = detection.label.clone();
                track.last_detection = detection.clone();
                if detection.score > track.best_detection.score {
                    track.best_detection = detection.clone();
                    track.best_pts_ns = pts_ns;
                }
                let mut became_confirmed = false;
                match previous_state {
                    TrackState::Tentative => {
                        if track.hits >= self.config.min_hits {
                            track.state = TrackState::Confirmed;
                            became_confirmed = true;
                        }
                    }
                    TrackState::Lost => {
                        track.state = TrackState::Confirmed;
                    }
                    TrackState::Confirmed | TrackState::Ended => {}
                }
                events.push(track.event(
                    TrackEventKind::Updated,
                    pts_ns,
                    Some(detection.clone()),
                    None,
                ));
                if became_confirmed {
                    events.push(track.event(
                        TrackEventKind::Confirmed,
                        pts_ns,
                        Some(detection.clone()),
                        None,
                    ));
                }
                observations.push(TrackObservation {
                    detection_index,
                    track_id,
                    state: track.state,
                });
                continue;
            }

            let mut lost_event = None;
            let mut end_reason = None;
            {
                let track = self
                    .tracks
                    .get_mut(&track_id)
                    .expect("unmatched track must still exist");
                track.missed = track.missed.saturating_add(1);
                if track.missed > self.config.max_age {
                    end_reason = Some(if track.state == TrackState::Tentative {
                        TrackEndReason::Unconfirmed
                    } else {
                        TrackEndReason::Timeout
                    });
                } else if track.state == TrackState::Confirmed && track.missed == 1 {
                    track.state = TrackState::Lost;
                    lost_event = Some(track.event(TrackEventKind::Lost, pts_ns, None, None));
                }
            }
            if let Some(event) = lost_event {
                events.push(event);
            }
            if let Some(reason) = end_reason {
                let mut track = self
                    .tracks
                    .remove(&track_id)
                    .expect("timed out track must still exist");
                track.state = TrackState::Ended;
                self.ended = self.ended.saturating_add(1);
                events.push(track.event(TrackEventKind::Ended, pts_ns, None, Some(reason)));
            }
        }

        for (detection_index, detection) in detections.iter().enumerate() {
            if matched_detections[detection_index].is_some() {
                continue;
            }
            if self.tracks.len() >= self.config.max_tracks {
                self.dropped = self.dropped.saturating_add(1);
                continue;
            }
            let track_id = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            self.started = self.started.saturating_add(1);
            let mut track = Track {
                id: track_id,
                label: detection.label.clone(),
                class_id: detection.class_id,
                state: TrackState::Tentative,
                hits: 1,
                missed: 0,
                last_detection: detection.clone(),
                best_detection: detection.clone(),
                best_pts_ns: pts_ns,
            };
            events.push(track.event(
                TrackEventKind::Started,
                pts_ns,
                Some(detection.clone()),
                None,
            ));
            if track.hits >= self.config.min_hits {
                track.state = TrackState::Confirmed;
                events.push(track.event(
                    TrackEventKind::Confirmed,
                    pts_ns,
                    Some(detection.clone()),
                    None,
                ));
            }
            observations.push(TrackObservation {
                detection_index,
                track_id,
                state: track.state,
            });
            self.tracks.insert(track_id, track);
        }
        observations.sort_by_key(|observation| observation.detection_index);
        FrameTracking {
            frame_index: self.frame_index,
            pts_ns,
            observations,
            events,
        }
    }

    pub fn finish(&mut self, reason: TrackEndReason) -> Vec<TrackEvent> {
        let pts_ns = self.last_pts_ns.unwrap_or(0);
        let events = self.end_all(reason, pts_ns);
        self.last_pts_ns = None;
        events
    }

    fn end_all(&mut self, reason: TrackEndReason, pts_ns: u64) -> Vec<TrackEvent> {
        let track_ids: Vec<u64> = self.tracks.keys().copied().collect();
        let mut events = Vec::with_capacity(track_ids.len());
        for track_id in track_ids {
            let Some(mut track) = self.tracks.remove(&track_id) else {
                continue;
            };
            track.state = TrackState::Ended;
            self.ended = self.ended.saturating_add(1);
            events.push(track.event(TrackEventKind::Ended, pts_ns, None, Some(reason)));
        }
        events
    }
}

pub fn normalized_iou(left: &NormalizedBox, right: &NormalizedBox) -> f64 {
    let x1 = f64::from(left.xmin.max(right.xmin));
    let y1 = f64::from(left.ymin.max(right.ymin));
    let x2 = f64::from(left.xmax.min(right.xmax));
    let y2 = f64::from(left.ymax.min(right.ymax));
    let width = (x2 - x1).max(0.0);
    let height = (y2 - y1).max(0.0);
    let intersection = width * height;
    let left_area = (f64::from(left.xmax) - f64::from(left.xmin)).max(0.0)
        * (f64::from(left.ymax) - f64::from(left.ymin)).max(0.0);
    let right_area = (f64::from(right.xmax) - f64::from(right.xmin)).max(0.0)
        * (f64::from(right.ymax) - f64::from(right.ymin)).max(0.0);
    let union = left_area + right_area - intersection;
    if union > 0.0 {
        (intersection / union).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
fn pixel_box(normalized: &NormalizedBox, width: u32, height: u32) -> crate::metadata::BoxMetadata {
    let x = (normalized.xmin.clamp(0.0, 1.0) * width as f32) as u32;
    let y = (normalized.ymin.clamp(0.0, 1.0) * height as f32) as u32;
    let xmax = (normalized.xmax.clamp(0.0, 1.0) * width as f32) as u32;
    let ymax = (normalized.ymax.clamp(0.0, 1.0) * height as f32) as u32;
    crate::metadata::BoxMetadata {
        x,
        y,
        width: xmax.saturating_sub(x),
        height: ymax.saturating_sub(y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> TrackingConfig {
        TrackingConfig {
            enabled: true,
            iou_threshold: 0.3,
            max_age: 2,
            min_hits: 2,
            max_tracks: 8,
        }
    }

    fn detection(
        label: &str,
        class_id: u32,
        score: f32,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Detection {
        let normalized_box = NormalizedBox {
            xmin: x,
            ymin: y,
            xmax: x + width,
            ymax: y + height,
        };
        Detection {
            label: label.to_string(),
            class_id,
            score,
            box_: pixel_box(&normalized_box, 100, 100),
            normalized_box,
        }
    }

    fn kinds(events: &[TrackEvent]) -> Vec<TrackEventKind> {
        events.iter().map(|event| event.kind).collect()
    }

    #[test]
    fn disabled_tracker_produces_no_observations_or_events() {
        let mut tracker = ObjectTracker::new(TrackingConfig::default()).unwrap();
        let result = tracker.observe_frame(0, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert!(result.observations.is_empty());
        assert!(result.events.is_empty());
        assert_eq!(tracker.totals(), TrackingTotals::default());
        assert!(tracker.finish(TrackEndReason::Stopped).is_empty());
    }

    #[test]
    fn stable_ids_survive_movement_and_empty_frames_and_choose_the_best_detection() {
        let mut cfg = config();
        cfg.min_hits = 1;
        cfg.max_age = 1;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        let frame0 = tracker.observe_frame(
            1_000,
            &[detection("person", 0, 0.7, 0.10, 0.10, 0.20, 0.20)],
        );
        assert_eq!(frame0.observations.len(), 1);
        assert_eq!(frame0.observations[0].track_id, 1);
        assert_eq!(
            kinds(&frame0.events),
            vec![TrackEventKind::Started, TrackEventKind::Confirmed]
        );
        assert_eq!(frame0.events[0].state, TrackState::Tentative);
        assert_eq!(frame0.events[1].state, TrackState::Confirmed);

        let frame1 = tracker.observe_frame(
            2_000,
            &[detection("person", 0, 0.95, 0.12, 0.10, 0.20, 0.20)],
        );
        assert_eq!(frame1.observations[0].track_id, 1);
        assert_eq!(kinds(&frame1.events), vec![TrackEventKind::Updated]);
        assert_eq!(frame1.events[0].state, TrackState::Confirmed);
        assert!((frame1.events[0].best_detection.score - 0.95).abs() < 1e-6);
        assert_eq!(frame1.events[0].best_pts_ns, 2_000);

        let frame2 = tracker.observe_frame(3_000, &[]);
        assert_eq!(kinds(&frame2.events), vec![TrackEventKind::Lost]);
        let frame3 = tracker.observe_frame(4_000, &[]);
        assert_eq!(kinds(&frame3.events), vec![TrackEventKind::Ended]);
        assert_eq!(frame3.events[0].reason, Some(TrackEndReason::Timeout));
        assert_eq!(frame3.events[0].state, TrackState::Ended);
        assert_eq!(tracker.totals().active, 0);
        assert_eq!(tracker.totals().started, 1);
        assert_eq!(tracker.totals().ended, 1);
    }

    #[test]
    fn lifecycle_emits_started_updated_confirmed_lost_and_ended_in_order() {
        let mut tracker = ObjectTracker::new(config()).unwrap();
        let first =
            tracker.observe_frame(100, &[detection("person", 0, 0.8, 0.10, 0.10, 0.20, 0.20)]);
        assert_eq!(kinds(&first.events), vec![TrackEventKind::Started]);
        assert_eq!(first.events[0].state, TrackState::Tentative);

        let second =
            tracker.observe_frame(200, &[detection("person", 0, 0.9, 0.11, 0.10, 0.20, 0.20)]);
        assert_eq!(
            kinds(&second.events),
            vec![TrackEventKind::Updated, TrackEventKind::Confirmed]
        );
        assert_eq!(second.events[1].state, TrackState::Confirmed);

        let lost = tracker.observe_frame(300, &[]);
        assert_eq!(kinds(&lost.events), vec![TrackEventKind::Lost]);
        assert_eq!(lost.events[0].state, TrackState::Lost);

        let reacquired =
            tracker.observe_frame(400, &[detection("person", 0, 0.85, 0.12, 0.10, 0.20, 0.20)]);
        assert_eq!(kinds(&reacquired.events), vec![TrackEventKind::Updated]);
        assert_eq!(reacquired.events[0].state, TrackState::Confirmed);

        let ended = tracker.finish(TrackEndReason::Stopped);
        assert_eq!(kinds(&ended), vec![TrackEventKind::Ended]);
        assert_eq!(ended[0].reason, Some(TrackEndReason::Stopped));
    }

    #[test]
    fn tentative_tracks_end_as_unconfirmed_after_max_age() {
        let mut cfg = config();
        cfg.min_hits = 3;
        cfg.max_age = 0;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        let first = tracker.observe_frame(0, &[detection("car", 2, 0.8, 0.2, 0.2, 0.2, 0.2)]);
        assert_eq!(kinds(&first.events), vec![TrackEventKind::Started]);
        let missed = tracker.observe_frame(100, &[]);
        assert_eq!(kinds(&missed.events), vec![TrackEventKind::Ended]);
        assert_eq!(missed.events[0].reason, Some(TrackEndReason::Unconfirmed));
        assert_eq!(missed.events[0].hits, 1);
        assert_eq!(missed.events[0].missed, 1);
        assert_eq!(tracker.totals().ended, 1);
    }

    #[test]
    fn iou_threshold_controls_matching_sensitivity() {
        let first = detection("person", 0, 0.9, 0.10, 0.10, 0.20, 0.20);
        let moved = detection("person", 0, 0.9, 0.17, 0.10, 0.20, 0.20);
        let iou = normalized_iou(&first.normalized_box, &moved.normalized_box);
        assert!(iou > 0.35 && iou < 0.5, "unexpected IoU {iou}");

        let mut permissive = config();
        permissive.min_hits = 1;
        permissive.iou_threshold = 0.3;
        let mut permissive_tracker = ObjectTracker::new(permissive).unwrap();
        permissive_tracker.observe_frame(0, std::slice::from_ref(&first));
        let matched = permissive_tracker.observe_frame(100, std::slice::from_ref(&moved));
        assert_eq!(matched.observations[0].track_id, 1);
        assert_eq!(kinds(&matched.events), vec![TrackEventKind::Updated]);

        let mut strict = config();
        strict.min_hits = 1;
        strict.iou_threshold = 0.6;
        let mut strict_tracker = ObjectTracker::new(strict).unwrap();
        strict_tracker.observe_frame(0, &[first]);
        let new_track = strict_tracker.observe_frame(100, &[moved]);
        assert_eq!(new_track.observations[0].track_id, 2);
        assert_eq!(
            kinds(&new_track.events),
            vec![
                TrackEventKind::Lost,
                TrackEventKind::Started,
                TrackEventKind::Confirmed
            ]
        );
    }

    #[test]
    fn class_mismatch_starts_a_new_track_while_label_text_can_refresh() {
        let mut cfg = config();
        cfg.min_hits = 1;
        cfg.max_age = 0;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        tracker.observe_frame(0, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        let same_class =
            tracker.observe_frame(100, &[detection("human", 0, 0.8, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(same_class.observations[0].track_id, 1);
        assert_eq!(same_class.events[0].label, "human");

        let different_class =
            tracker.observe_frame(200, &[detection("car", 2, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(different_class.observations[0].track_id, 2);
        let started = different_class
            .events
            .iter()
            .find(|event| event.kind == TrackEventKind::Started)
            .expect("new class must start a track");
        assert_eq!(started.track_id, 2);
        assert_eq!(started.class_id, 2);
    }

    #[test]
    fn multiple_objects_crossing_boxes_and_duplicate_detections_are_deterministic() {
        let mut cfg = config();
        cfg.min_hits = 1;
        cfg.max_age = 1;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        let frame0 = tracker.observe_frame(
            0,
            &[
                detection("person", 0, 0.9, 0.10, 0.20, 0.20, 0.30),
                detection("person", 0, 0.8, 0.55, 0.20, 0.20, 0.30),
            ],
        );
        assert_eq!(
            frame0
                .observations
                .iter()
                .map(|observation| observation.track_id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

        let crossed = tracker.observe_frame(
            100,
            &[
                detection("person", 0, 0.85, 0.58, 0.20, 0.20, 0.30),
                detection("person", 0, 0.88, 0.13, 0.20, 0.20, 0.30),
            ],
        );
        let by_detection: Vec<(usize, u64)> = crossed
            .observations
            .iter()
            .map(|observation| (observation.detection_index, observation.track_id))
            .collect();
        assert_eq!(by_detection, vec![(0, 2), (1, 1)]);

        let duplicate = tracker.observe_frame(
            200,
            &[
                detection("person", 0, 0.95, 0.13, 0.20, 0.20, 0.30),
                detection("person", 0, 0.70, 0.13, 0.20, 0.20, 0.30),
                detection("person", 0, 0.80, 0.58, 0.20, 0.20, 0.30),
            ],
        );
        assert_eq!(duplicate.observations.len(), 3);
        assert_eq!(duplicate.observations[0].track_id, 1);
        assert_eq!(duplicate.observations[1].track_id, 3);
        assert_eq!(duplicate.observations[2].track_id, 2);
        assert_eq!(tracker.totals().active, 3);
        assert_eq!(tracker.totals().started, 3);
    }

    #[test]
    fn bounded_track_capacity_drops_new_detections_and_keeps_ids_monotonic() {
        let mut cfg = config();
        cfg.min_hits = 1;
        cfg.max_age = 0;
        cfg.max_tracks = 1;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        let first = tracker.observe_frame(
            0,
            &[
                detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2),
                detection("car", 2, 0.8, 0.7, 0.7, 0.2, 0.2),
            ],
        );
        assert_eq!(first.observations.len(), 1);
        assert_eq!(first.observations[0].track_id, 1);
        assert_eq!(
            first
                .events
                .iter()
                .filter(|event| event.kind == TrackEventKind::Started)
                .count(),
            1
        );
        assert_eq!(
            tracker.totals(),
            TrackingTotals {
                active: 1,
                started: 1,
                ended: 0,
                dropped: 1,
            }
        );

        tracker.observe_frame(100, &[]);
        let next = tracker.observe_frame(200, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(next.observations[0].track_id, 2);
        assert_eq!(tracker.totals().started, 2);
        assert_eq!(tracker.totals().ended, 1);
    }

    #[test]
    fn empty_frames_age_tracks_and_are_safe_without_tracks() {
        let mut tracker = ObjectTracker::new(config()).unwrap();
        let empty = tracker.observe_frame(0, &[]);
        assert!(empty.events.is_empty());
        assert_eq!(empty.frame_index, 1);

        tracker.observe_frame(100, &[detection("dog", 16, 0.8, 0.3, 0.3, 0.2, 0.2)]);
        for expected_missed in 1u64..=3 {
            let frame = tracker.observe_frame(100 + expected_missed * 100, &[]);
            if expected_missed <= 2 {
                assert!(frame.events.is_empty());
                assert_eq!(tracker.totals().active, 1);
            } else {
                assert_eq!(kinds(&frame.events), vec![TrackEventKind::Ended]);
                assert_eq!(frame.events[0].reason, Some(TrackEndReason::Unconfirmed));
                assert_eq!(frame.events[0].missed, 3);
            }
        }
        assert_eq!(tracker.totals().active, 0);
    }

    #[test]
    fn finish_and_pts_rewinds_end_tracks_and_preserve_monotonic_ids() {
        let mut cfg = config();
        cfg.min_hits = 1;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        let first =
            tracker.observe_frame(1_000, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(first.observations[0].track_id, 1);

        let seek_events = tracker.finish(TrackEndReason::Reset);
        assert_eq!(kinds(&seek_events), vec![TrackEventKind::Ended]);
        assert_eq!(seek_events[0].reason, Some(TrackEndReason::Reset));
        assert_eq!(seek_events[0].pts_ns, 1_000);
        assert_eq!(tracker.totals().active, 0);

        let second =
            tracker.observe_frame(1_000, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(second.observations[0].track_id, 2);
        assert_eq!(
            kinds(&second.events),
            vec![TrackEventKind::Started, TrackEventKind::Confirmed]
        );

        let rewind = tracker.observe_frame(500, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(rewind.observations[0].track_id, 3);
        assert_eq!(
            kinds(&rewind.events),
            vec![
                TrackEventKind::Ended,
                TrackEventKind::Started,
                TrackEventKind::Confirmed
            ]
        );
        assert_eq!(rewind.events[0].track_id, 2);
        assert_eq!(rewind.events[0].reason, Some(TrackEndReason::Reset));

        let stop_events = tracker.finish(TrackEndReason::Stopped);
        assert_eq!(stop_events.len(), 1);
        assert_eq!(stop_events[0].track_id, 3);
        assert_eq!(stop_events[0].reason, Some(TrackEndReason::Stopped));
        assert_eq!(
            tracker.totals(),
            TrackingTotals {
                active: 0,
                started: 3,
                ended: 3,
                dropped: 0,
            }
        );
    }

    #[test]
    fn long_pts_gaps_without_detection_frames_do_not_age_tracks() {
        let mut cfg = config();
        cfg.min_hits = 1;
        cfg.max_age = 1;
        let mut tracker = ObjectTracker::new(cfg).unwrap();
        let first = tracker.observe_frame(0, &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(first.observations[0].track_id, 1);

        let after_gap = tracker.observe_frame(
            60_000_000_000,
            &[detection("person", 0, 0.9, 0.1, 0.1, 0.2, 0.2)],
        );
        assert_eq!(after_gap.observations[0].track_id, 1);
        assert_eq!(kinds(&after_gap.events), vec![TrackEventKind::Updated]);
        assert_eq!(tracker.totals().active, 1);
        assert_eq!(tracker.totals().ended, 0);

        let ended = tracker.finish(TrackEndReason::Stopped);
        assert_eq!(kinds(&ended), vec![TrackEventKind::Ended]);
    }

    #[test]
    fn repeated_identical_inputs_are_deterministic() {
        let run = || {
            let mut cfg = config();
            cfg.min_hits = 2;
            cfg.max_age = 1;
            let mut tracker = ObjectTracker::new(cfg).unwrap();
            let frames = [
                vec![
                    detection("person", 0, 0.8, 0.1, 0.1, 0.2, 0.2),
                    detection("car", 2, 0.7, 0.6, 0.6, 0.2, 0.2),
                ],
                vec![
                    detection("car", 2, 0.9, 0.62, 0.6, 0.2, 0.2),
                    detection("person", 0, 0.85, 0.11, 0.1, 0.2, 0.2),
                ],
                Vec::new(),
            ];
            let mut outputs = Vec::new();
            for (index, detections) in frames.iter().enumerate() {
                outputs.push(tracker.observe_frame(index as u64 * 100, detections));
            }
            outputs.push(FrameTracking {
                frame_index: 0,
                pts_ns: 0,
                observations: Vec::new(),
                events: tracker.finish(TrackEndReason::Stopped),
            });
            outputs
        };
        assert_eq!(run(), run());
    }
}
