use std::fmt::Write as _;

use crate::tracking::TrackingTotals;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DetectionTotals {
    pub frames: u64,
    pub detections: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MotionTotals {
    pub evaluated: u64,
    pub triggered: u64,
    pub skipped: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatsSample {
    pub frames_in: u64,
    pub frames_out: u64,
    pub detect_dropped: u64,
    pub save_dropped: u64,
    pub sink_rendered: u64,
    pub handler_saved: u64,
    pub handler_rejected: u64,
    pub detections: Option<DetectionTotals>,
    pub motion: Option<MotionTotals>,
    pub tracking: Option<TrackingTotals>,
    pub latency_us: Option<i32>,
    pub queue_max: u64,
    pub use_handler_saved: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CameraStats {
    pub frames_in: u64,
    pub frames_out: u64,
    pub detect_dropped: u64,
    pub save_dropped: u64,
    pub saved: u64,
    pub rejected: u64,
    pub detections: Option<u64>,
    pub latency_ms: Option<f64>,
    pub queue_max: u64,
    pub pruned: u64,
    pub motion: Option<MotionTotals>,
    pub tracking: Option<TrackingTotals>,
}

impl CameraStats {
    pub fn dropped(&self) -> u64 {
        self.detect_dropped
            .saturating_add(self.save_dropped)
            .saturating_add(self.rejected)
    }

    pub fn format_log(&self, camera_id: &str) -> String {
        let detections = self
            .detections
            .map(|count| count.to_string())
            .unwrap_or_else(|| "n/a".to_string());
        let latency_ms = self
            .latency_ms
            .map(|latency| format!("{latency:.3}"))
            .unwrap_or_else(|| "n/a".to_string());
        let mut line = String::new();
        let _ = write!(
            line,
            "pharus[{camera_id}]: stats: frames_in={} frames_out={} dropped={} \
             detect_dropped={} save_dropped={} saved={} rejected={} detections={} \
             latency_ms={} queue_max={} pruned={}",
            self.frames_in,
            self.frames_out,
            self.dropped(),
            self.detect_dropped,
            self.save_dropped,
            self.saved,
            self.rejected,
            detections,
            latency_ms,
            self.queue_max,
            self.pruned,
        );
        if let Some(motion) = self.motion {
            let _ = write!(
                line,
                " motion_evaluated={} motion_triggered={} motion_skipped={}",
                motion.evaluated, motion.triggered, motion.skipped
            );
        }
        if let Some(tracking) = self.tracking {
            let _ = write!(
                line,
                " tracking_active={} tracking_started={} tracking_ended={} tracking_dropped={}",
                tracking.active, tracking.started, tracking.ended, tracking.dropped
            );
        }
        line
    }
}

#[derive(Debug, Clone, Default)]
pub struct StatsTracker {
    last: StatsSample,
    totals: CameraStats,
}

impl StatsTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_pipeline(&mut self) {
        self.last = StatsSample::default();
        self.totals.latency_ms = None;
    }

    pub fn observe(&mut self, sample: &StatsSample) {
        self.totals.frames_in += counter_delta(sample.frames_in, &mut self.last.frames_in);
        self.totals.frames_out += counter_delta(sample.frames_out, &mut self.last.frames_out);
        self.totals.detect_dropped +=
            counter_delta(sample.detect_dropped, &mut self.last.detect_dropped);
        self.totals.save_dropped += counter_delta(sample.save_dropped, &mut self.last.save_dropped);
        if sample.use_handler_saved {
            self.totals.saved += counter_delta(sample.handler_saved, &mut self.last.handler_saved);
            self.totals.rejected +=
                counter_delta(sample.handler_rejected, &mut self.last.handler_rejected);
        } else {
            self.totals.saved += counter_delta(sample.sink_rendered, &mut self.last.sink_rendered);
        }
        if let Some(detections) = sample.detections {
            let last = self
                .last
                .detections
                .get_or_insert(DetectionTotals::default());
            let frames_delta = counter_delta(detections.frames, &mut last.frames);
            let detections_delta = counter_delta(detections.detections, &mut last.detections);
            let _ = frames_delta;
            let total = self.totals.detections.get_or_insert(0);
            *total += detections_delta;
        }
        if let Some(motion) = sample.motion {
            let last = self.last.motion.get_or_insert(MotionTotals::default());
            let evaluated = counter_delta(motion.evaluated, &mut last.evaluated);
            let triggered = counter_delta(motion.triggered, &mut last.triggered);
            let skipped = counter_delta(motion.skipped, &mut last.skipped);
            let total = self.totals.motion.get_or_insert(MotionTotals::default());
            total.evaluated += evaluated;
            total.triggered += triggered;
            total.skipped += skipped;
        }
        if let Some(tracking) = sample.tracking {
            self.totals.tracking = Some(tracking);
        }
        match sample.latency_us {
            Some(us) if us > 0 => {
                self.totals.latency_ms = Some(f64::from(us) / 1000.0);
            }
            Some(us) if us < 0 => {
                self.totals.latency_ms = None;
            }
            _ => {}
        }
        self.totals.queue_max = self.totals.queue_max.max(sample.queue_max);
    }

    pub fn record_pruned(&mut self, removed: usize) {
        self.totals.pruned = self.totals.pruned.saturating_add(removed as u64);
    }

    pub fn totals(&self) -> &CameraStats {
        &self.totals
    }
}

fn counter_delta(current: u64, last: &mut u64) -> u64 {
    let delta = if current >= *last {
        current - *last
    } else {
        current
    };
    *last = current;
    delta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_includes_all_required_fields_and_optional_values() {
        let stats = CameraStats {
            frames_in: 100,
            frames_out: 10,
            detect_dropped: 90,
            save_dropped: 2,
            saved: 7,
            rejected: 1,
            detections: Some(15),
            latency_ms: Some(18.4),
            queue_max: 4,
            pruned: 3,
            motion: None,
            tracking: None,
        };
        assert_eq!(stats.dropped(), 93);
        assert_eq!(
            stats.format_log("cam0"),
            "pharus[cam0]: stats: frames_in=100 frames_out=10 dropped=93 \
             detect_dropped=90 save_dropped=2 saved=7 rejected=1 detections=15 \
             latency_ms=18.400 queue_max=4 pruned=3"
        );

        let empty = CameraStats::default();
        assert_eq!(
            empty.format_log("cam1"),
            "pharus[cam1]: stats: frames_in=0 frames_out=0 dropped=0 \
             detect_dropped=0 save_dropped=0 saved=0 rejected=0 detections=n/a \
             latency_ms=n/a queue_max=0 pruned=0"
        );
    }

    #[test]
    fn tracker_accumulates_native_and_supervisor_counters() {
        let mut tracker = StatsTracker::new();
        tracker.observe(&StatsSample {
            frames_in: 10,
            frames_out: 4,
            detect_dropped: 6,
            save_dropped: 0,
            sink_rendered: 4,
            detections: Some(DetectionTotals {
                frames: 4,
                detections: 5,
            }),
            latency_us: Some(12_500),
            queue_max: 2,
            ..StatsSample::default()
        });
        let totals = tracker.totals();
        assert_eq!(totals.frames_in, 10);
        assert_eq!(totals.frames_out, 4);
        assert_eq!(totals.detect_dropped, 6);
        assert_eq!(totals.saved, 4);
        assert_eq!(totals.rejected, 0);
        assert_eq!(totals.detections, Some(5));
        assert_eq!(totals.latency_ms, Some(12.5));
        assert_eq!(totals.queue_max, 2);

        tracker.observe(&StatsSample {
            frames_in: 25,
            frames_out: 10,
            detect_dropped: 15,
            save_dropped: 2,
            sink_rendered: 8,
            detections: Some(DetectionTotals {
                frames: 10,
                detections: 13,
            }),
            latency_us: Some(20_000),
            queue_max: 5,
            ..StatsSample::default()
        });
        let totals = tracker.totals();
        assert_eq!(totals.frames_in, 25);
        assert_eq!(totals.frames_out, 10);
        assert_eq!(totals.detect_dropped, 15);
        assert_eq!(totals.save_dropped, 2);
        assert_eq!(totals.saved, 8);
        assert_eq!(totals.detections, Some(13));
        assert_eq!(totals.latency_ms, Some(20.0));
        assert_eq!(totals.queue_max, 5);
        assert_eq!(totals.dropped(), 17);
    }

    #[test]
    fn tracker_uses_handler_saved_and_rejected_counts_for_staged_modes() {
        let mut tracker = StatsTracker::new();
        tracker.observe(&StatsSample {
            frames_in: 5,
            frames_out: 5,
            sink_rendered: 5,
            handler_saved: 3,
            handler_rejected: 2,
            use_handler_saved: true,
            ..StatsSample::default()
        });
        tracker.observe(&StatsSample {
            frames_in: 5,
            frames_out: 5,
            sink_rendered: 5,
            handler_saved: 3,
            handler_rejected: 2,
            use_handler_saved: true,
            ..StatsSample::default()
        });
        let totals = tracker.totals();
        assert_eq!(totals.saved, 3);
        assert_eq!(totals.rejected, 2);
        assert_eq!(totals.dropped(), 2);
    }

    #[test]
    fn tracker_handles_counter_resets_and_pipeline_restarts() {
        let mut tracker = StatsTracker::new();
        tracker.observe(&StatsSample {
            frames_in: 20,
            frames_out: 8,
            detect_dropped: 12,
            sink_rendered: 4,
            detections: Some(DetectionTotals {
                frames: 8,
                detections: 9,
            }),
            latency_us: Some(10_000),
            ..StatsSample::default()
        });
        tracker.observe(&StatsSample {
            frames_in: 5,
            frames_out: 2,
            detect_dropped: 3,
            sink_rendered: 2,
            detections: Some(DetectionTotals {
                frames: 2,
                detections: 4,
            }),
            latency_us: Some(5_000),
            ..StatsSample::default()
        });
        let totals = tracker.totals();
        assert_eq!(totals.frames_in, 25);
        assert_eq!(totals.frames_out, 10);
        assert_eq!(totals.detect_dropped, 15);
        assert_eq!(totals.saved, 6);
        assert_eq!(totals.detections, Some(13));

        tracker.begin_pipeline();
        assert_eq!(tracker.totals().latency_ms, None);
        tracker.observe(&StatsSample {
            frames_in: 7,
            frames_out: 3,
            detect_dropped: 4,
            sink_rendered: 3,
            detections: Some(DetectionTotals {
                frames: 3,
                detections: 2,
            }),
            latency_us: Some(8_000),
            ..StatsSample::default()
        });
        let totals = tracker.totals();
        assert_eq!(totals.frames_in, 32);
        assert_eq!(totals.frames_out, 13);
        assert_eq!(totals.detect_dropped, 19);
        assert_eq!(totals.saved, 9);
        assert_eq!(totals.detections, Some(15));
        assert_eq!(totals.latency_ms, Some(8.0));
    }

    #[test]
    fn motion_counters_are_additive_in_logs_and_accumulate_across_restarts() {
        let stats = CameraStats {
            motion: Some(MotionTotals {
                evaluated: 10,
                triggered: 3,
                skipped: 7,
            }),
            ..CameraStats::default()
        };
        assert!(
            stats
                .format_log("cam0")
                .ends_with(" motion_evaluated=10 motion_triggered=3 motion_skipped=7"),
            "{}",
            stats.format_log("cam0")
        );

        let mut tracker = StatsTracker::new();
        tracker.observe(&StatsSample {
            motion: Some(MotionTotals {
                evaluated: 5,
                triggered: 2,
                skipped: 3,
            }),
            ..StatsSample::default()
        });
        tracker.observe(&StatsSample {
            motion: Some(MotionTotals {
                evaluated: 8,
                triggered: 2,
                skipped: 6,
            }),
            ..StatsSample::default()
        });
        tracker.begin_pipeline();
        tracker.observe(&StatsSample {
            motion: Some(MotionTotals {
                evaluated: 4,
                triggered: 1,
                skipped: 3,
            }),
            ..StatsSample::default()
        });
        assert_eq!(
            tracker.totals().motion,
            Some(MotionTotals {
                evaluated: 12,
                triggered: 3,
                skipped: 9,
            })
        );
    }

    #[test]
    fn tracking_totals_are_additive_in_logs_and_preserved_across_restarts() {
        let tracking = TrackingTotals {
            active: 2,
            started: 5,
            ended: 3,
            dropped: 1,
        };
        let stats = CameraStats {
            tracking: Some(tracking),
            ..CameraStats::default()
        };
        assert!(
            stats.format_log("cam0").ends_with(
                " tracking_active=2 tracking_started=5 tracking_ended=3 tracking_dropped=1"
            ),
            "{}",
            stats.format_log("cam0")
        );

        let mut tracker = StatsTracker::new();
        tracker.observe(&StatsSample {
            tracking: Some(TrackingTotals {
                active: 1,
                started: 2,
                ended: 1,
                dropped: 0,
            }),
            ..StatsSample::default()
        });
        tracker.observe(&StatsSample {
            tracking: Some(tracking),
            ..StatsSample::default()
        });
        tracker.begin_pipeline();
        assert_eq!(tracker.totals().tracking, Some(tracking));
    }

    #[test]
    fn tracker_records_pruned_frames_without_changing_saved_totals() {
        let mut tracker = StatsTracker::new();
        tracker.record_pruned(2);
        tracker.observe(&StatsSample {
            sink_rendered: 3,
            ..StatsSample::default()
        });
        tracker.record_pruned(1);
        let totals = tracker.totals();
        assert_eq!(totals.saved, 3);
        assert_eq!(totals.pruned, 3);
    }
}
