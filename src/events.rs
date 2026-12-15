use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::metadata::Detection;
use crate::stats::CameraStats;
use crate::tracking::TrackEvent;

pub const DEFAULT_EVENT_QUEUE_CAPACITY: usize = 256;

const CONSUMER_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraState {
    Starting,
    Streaming,
    Restarting,
    #[default]
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRejectReason {
    LabelFilter,
    NoDetections,
    PendingDiscarded,
    RenameFailed,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DaemonEvent {
    CameraState {
        camera_id: String,
        state: CameraState,
        reason: Option<String>,
    },
    Error {
        camera_id: Option<String>,
        message: String,
    },
    FrameSaved {
        camera_id: String,
        filename: String,
        raw_filename: Option<String>,
        timestamp_unix_ns: u64,
        width: u32,
        height: u32,
        detections: Vec<Detection>,
    },
    FramePruned {
        camera_id: String,
        filename: String,
    },
    FrameRejected {
        camera_id: String,
        reason: FrameRejectReason,
    },
    DetectionUpdate {
        camera_id: String,
        detections: u64,
    },
    StatsUpdate {
        camera_id: String,
        stats: CameraStats,
    },
    StatsSummary {
        camera_id: String,
        stats: CameraStats,
        final_update: bool,
    },
    TrackLifecycle {
        camera_id: String,
        event: TrackEvent,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventCountersSnapshot {
    pub published: u64,
    pub dropped_total: u64,
    pub dropped_full: u64,
    pub dropped_disconnected: u64,
}

#[derive(Debug, Default)]
struct CounterInner {
    published: AtomicU64,
    dropped_full: AtomicU64,
    dropped_disconnected: AtomicU64,
}

#[derive(Debug, Clone, Default)]
pub struct EventCounterHandle {
    inner: Arc<CounterInner>,
}

impl EventCounterHandle {
    pub fn snapshot(&self) -> EventCountersSnapshot {
        let dropped_full = self.inner.dropped_full.load(Ordering::Relaxed);
        let dropped_disconnected = self.inner.dropped_disconnected.load(Ordering::Relaxed);
        EventCountersSnapshot {
            published: self.inner.published.load(Ordering::Relaxed),
            dropped_total: dropped_full.saturating_add(dropped_disconnected),
            dropped_full,
            dropped_disconnected,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventSendError {
    Full,
    Disconnected,
}

#[derive(Debug, Clone)]
pub struct EventPublisher {
    sender: SyncSender<DaemonEvent>,
    counters: EventCounterHandle,
    capacity: usize,
}

impl EventPublisher {
    pub fn try_send(&self, event: DaemonEvent) -> Result<(), EventSendError> {
        match self.sender.try_send(event) {
            Ok(()) => {
                self.counters
                    .inner
                    .published
                    .fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(mpsc::TrySendError::Full(_)) => {
                self.counters
                    .inner
                    .dropped_full
                    .fetch_add(1, Ordering::Relaxed);
                Err(EventSendError::Full)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.counters
                    .inner
                    .dropped_disconnected
                    .fetch_add(1, Ordering::Relaxed);
                Err(EventSendError::Disconnected)
            }
        }
    }

    pub fn counters(&self) -> EventCountersSnapshot {
        self.counters.snapshot()
    }

    pub fn dropped(&self) -> u64 {
        self.counters.snapshot().dropped_total
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn counter_handle(&self) -> EventCounterHandle {
        self.counters.clone()
    }
}

pub struct EventReceiver {
    receiver: Receiver<DaemonEvent>,
}

impl EventReceiver {
    pub fn recv_timeout(&self, timeout: Duration) -> Result<DaemonEvent, RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    pub fn try_recv(&self) -> Result<DaemonEvent, TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn drain(&self) -> Vec<DaemonEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }
        events
    }
}

pub fn event_channel(capacity: usize) -> (EventPublisher, EventReceiver) {
    let (sender, receiver) = mpsc::sync_channel(capacity);
    let publisher = EventPublisher {
        sender,
        counters: EventCounterHandle::default(),
        capacity,
    };
    (publisher, EventReceiver { receiver })
}

pub struct EventConsumer {
    stop: Arc<AtomicBool>,
    processed: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl EventConsumer {
    pub fn spawn<F>(receiver: EventReceiver, mut handler: F) -> Self
    where
        F: FnMut(DaemonEvent) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let processed = Arc::new(AtomicU64::new(0));
        let thread_stop = Arc::clone(&stop);
        let thread_processed = Arc::clone(&processed);
        let handle = thread::Builder::new()
            .name("pharus-events".to_string())
            .spawn(move || loop {
                if thread_stop.load(Ordering::Relaxed) {
                    while let Ok(event) = receiver.try_recv() {
                        handler(event);
                        thread_processed.fetch_add(1, Ordering::Relaxed);
                    }
                    break;
                }
                match receiver.recv_timeout(CONSUMER_POLL_INTERVAL) {
                    Ok(event) => {
                        handler(event);
                        thread_processed.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            })
            .expect("cannot spawn the event consumer thread");
        Self {
            stop,
            processed,
            handle: Some(handle),
        }
    }

    pub fn processed(&self) -> u64 {
        self.processed.load(Ordering::Relaxed)
    }

    pub fn stop(mut self) {
        self.stop_internal();
    }

    fn stop_internal(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EventConsumer {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_event(camera_id: &str, state: CameraState) -> DaemonEvent {
        DaemonEvent::CameraState {
            camera_id: camera_id.to_string(),
            state,
            reason: None,
        }
    }

    #[test]
    fn typed_events_cover_lifecycle_frames_detections_stats_and_errors() {
        let events = [
            state_event("cam0", CameraState::Starting),
            DaemonEvent::Error {
                camera_id: Some("cam0".to_string()),
                message: "boom".to_string(),
            },
            DaemonEvent::FrameSaved {
                camera_id: "cam0".to_string(),
                filename: "frame00000001.jpg".to_string(),
                raw_filename: Some("frame00000001_raw.jpg".to_string()),
                timestamp_unix_ns: 1_700_000_000_000_000_000,
                width: 640,
                height: 360,
                detections: Vec::new(),
            },
            DaemonEvent::FramePruned {
                camera_id: "cam0".to_string(),
                filename: "frame00000001.jpg".to_string(),
            },
            DaemonEvent::FrameRejected {
                camera_id: "cam0".to_string(),
                reason: FrameRejectReason::LabelFilter,
            },
            DaemonEvent::DetectionUpdate {
                camera_id: "cam0".to_string(),
                detections: 3,
            },
            DaemonEvent::StatsUpdate {
                camera_id: "cam0".to_string(),
                stats: CameraStats::default(),
            },
            DaemonEvent::StatsSummary {
                camera_id: "cam0".to_string(),
                stats: CameraStats::default(),
                final_update: true,
            },
            DaemonEvent::TrackLifecycle {
                camera_id: "cam0".to_string(),
                event: TrackEvent {
                    track_id: 1,
                    kind: crate::tracking::TrackEventKind::Started,
                    state: crate::tracking::TrackState::Tentative,
                    pts_ns: 100,
                    label: "person".to_string(),
                    class_id: 0,
                    hits: 1,
                    missed: 0,
                    detection: None,
                    best_detection: crate::metadata::Detection {
                        label: "person".to_string(),
                        class_id: 0,
                        score: 0.9,
                        box_: crate::metadata::BoxMetadata {
                            x: 0,
                            y: 0,
                            width: 10,
                            height: 10,
                        },
                        normalized_box: crate::metadata::NormalizedBox {
                            xmin: 0.0,
                            ymin: 0.0,
                            xmax: 0.1,
                            ymax: 0.1,
                        },
                    },
                    best_pts_ns: 100,
                    reason: None,
                },
            },
        ];
        assert_ne!(events[0], events[1]);
    }

    #[test]
    fn bounded_channel_try_send_drops_without_blocking_and_counts_drops() {
        let (publisher, receiver) = event_channel(2);
        assert_eq!(publisher.capacity(), 2);
        publisher
            .try_send(state_event("cam0", CameraState::Starting))
            .unwrap();
        publisher
            .try_send(state_event("cam0", CameraState::Streaming))
            .unwrap();
        assert_eq!(
            publisher.try_send(state_event("cam0", CameraState::Stopped)),
            Err(EventSendError::Full)
        );
        let counters = publisher.counters();
        assert_eq!(counters.published, 2);
        assert_eq!(counters.dropped_full, 1);
        assert_eq!(counters.dropped_disconnected, 0);
        assert_eq!(counters.dropped_total, 1);
        assert_eq!(publisher.dropped(), 1);

        let first = receiver.try_recv().unwrap();
        assert_eq!(first, state_event("cam0", CameraState::Starting));
        let second = receiver.try_recv().unwrap();
        assert_eq!(second, state_event("cam0", CameraState::Streaming));
        publisher
            .try_send(state_event("cam0", CameraState::Stopped))
            .unwrap();
        assert_eq!(
            receiver.try_recv().unwrap(),
            state_event("cam0", CameraState::Stopped)
        );
        assert_eq!(publisher.counters().published, 3);
    }

    #[test]
    fn disconnected_consumer_counts_drops_and_never_blocks() {
        let (publisher, receiver) = event_channel(4);
        drop(receiver);
        for index in 0..1000 {
            assert_eq!(
                publisher.try_send(DaemonEvent::DetectionUpdate {
                    camera_id: "cam0".to_string(),
                    detections: index,
                }),
                Err(EventSendError::Disconnected)
            );
        }
        let counters = publisher.counters();
        assert_eq!(counters.published, 0);
        assert_eq!(counters.dropped_full, 0);
        assert_eq!(counters.dropped_disconnected, 1000);
        assert_eq!(counters.dropped_total, 1000);
    }

    #[test]
    fn a_slow_consumer_does_not_block_the_producer() {
        let (publisher, receiver) = event_channel(1);
        let started = std::time::Instant::now();
        let mut sent = 0u64;
        let mut dropped = 0u64;
        for index in 0..10_000 {
            match publisher.try_send(DaemonEvent::DetectionUpdate {
                camera_id: "cam0".to_string(),
                detections: index,
            }) {
                Ok(()) => sent += 1,
                Err(EventSendError::Full) => dropped += 1,
                Err(EventSendError::Disconnected) => panic!("unexpected disconnect"),
            }
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(sent, 1);
        assert_eq!(dropped, 9_999);
        assert_eq!(publisher.dropped(), 9_999);
        assert_eq!(receiver.drain().len(), 1);
    }

    #[test]
    fn consumer_preserves_order_and_drains_on_shutdown() {
        let (publisher, receiver) = event_channel(64);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_thread = Arc::clone(&seen);
        let consumer = EventConsumer::spawn(receiver, move |event| {
            seen_thread.lock().unwrap().push(event);
        });
        for index in 0..20 {
            publisher
                .try_send(DaemonEvent::DetectionUpdate {
                    camera_id: "cam0".to_string(),
                    detections: index,
                })
                .unwrap();
        }
        consumer.stop();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 20);
        for (index, event) in seen.iter().enumerate() {
            assert_eq!(
                event,
                &DaemonEvent::DetectionUpdate {
                    camera_id: "cam0".to_string(),
                    detections: index as u64,
                }
            );
        }
    }

    #[test]
    fn consumer_shutdown_returns_promptly_when_idle_or_disconnected() {
        let (publisher, receiver) = event_channel(4);
        let consumer = EventConsumer::spawn(receiver, |_| {});
        let started = std::time::Instant::now();
        consumer.stop();
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(publisher);

        let (publisher, receiver) = event_channel(4);
        let consumer = EventConsumer::spawn(receiver, |_| {});
        drop(publisher);
        std::thread::sleep(Duration::from_millis(100));
        let started = std::time::Instant::now();
        consumer.stop();
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
