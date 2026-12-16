use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use gstreamer as gst;

use pharus::{
    event_channel, spawn_camera_with_options_and_index, ApiServer, CameraRuntimeOptions, Config,
    DaemonEvent, DisplayMode, DisplayPipeline, EventConsumer, IndexService, MetricsServer,
    MetricsStore, PipelineEvent,
};

fn main() -> Result<()> {
    let mut config_path = None;
    let mut display_override = false;
    let arguments = env::args().skip(1);
    for argument in arguments {
        match argument.as_str() {
            "--display" => display_override = true,
            "--help" | "-h" => {
                println!("usage: pharus [--display] [config.toml]");
                return Ok(());
            }
            value if !value.starts_with('-') && config_path.is_none() => {
                config_path = Some(value.to_string());
            }
            other => bail!("unknown argument {other:?}"),
        }
    }
    let config_path =
        PathBuf::from(config_path.unwrap_or_else(|| "config/pharus.toml".to_string()));
    let mut config = Config::load(&config_path)?;
    if display_override {
        config.output.display = true;
    }

    gst::init().context("cannot initialize GStreamer")?;
    if config.motion.enabled {
        pharus::register_motion_elements().context(
            "motion gating is enabled but a built-in motion gating GStreamer element is unavailable",
        )?;
    }
    let detector = Arc::new(pharus::resolve_detector(&config.detector)?);
    pharus::pipeline::preflight_detector(&detector)
        .context("the configured detector is not usable")?;
    if config.output.metadata {
        pharus::validate_metadata_detector(&detector)?;
    }
    if config.index.enabled {
        pharus::validate_index_detector(&detector)?;
    }
    if config.tracking.enabled {
        pharus::validate_tracking_detector(&detector)?;
    }
    pharus::LabelFilter::resolve(&detector, &config.output.label_filter)?;
    fs::create_dir_all(&config.output.root)
        .with_context(|| format!("cannot create {}", config.output.root.display()))?;
    let index_service = if config.index.enabled {
        Some(IndexService::start(&config.index.path).with_context(|| {
            format!(
                "cannot start the SQLite index at {}",
                config.index.path.display()
            )
        })?)
    } else {
        None
    };

    let (events, receiver) = event_channel(config.metrics.event_queue_capacity);
    let metrics_store = MetricsStore::from_publisher(
        config.cameras.iter().map(|camera| camera.id.clone()),
        &events,
    );
    let metrics_server = if config.metrics.enabled {
        let address = config.metrics.bind_addr()?;
        Some(
            MetricsServer::start(metrics_store.clone(), address).with_context(|| {
                format!(
                    "cannot start the metrics endpoint on {}",
                    config.metrics.bind
                )
            })?,
        )
    } else {
        None
    };
    let api_server = if config.api.enabled {
        Some(
            ApiServer::start_with_config_and_metrics(
                &config.index.path,
                &config.output.root,
                &config.api,
                &config,
                metrics_store.api_metrics(),
            )
            .with_context(|| {
                format!(
                    "cannot start the API endpoint or the SQLite index at {}",
                    config.index.path.display()
                )
            })?,
        )
    } else {
        None
    };
    let consumer_store = metrics_store.clone();
    let consumer_index = index_service.as_ref().map(IndexService::handle);
    let event_consumer = EventConsumer::spawn(receiver, move |event| {
        if let Some(index) = consumer_index.as_ref() {
            index.submit(&event);
        }
        consumer_store.apply(event);
    });

    let mut output = config.output.clone();
    let mut display = if output.display {
        match output.display_mode {
            DisplayMode::Tiled => match DisplayPipeline::start(&config.cameras, &output) {
                Ok(pipeline) => Some(pipeline),
                Err(error) => {
                    eprintln!(
                        "pharus: tiled display unavailable ({error:#}); \
                         falling back to per-camera windows"
                    );
                    output.display_mode = DisplayMode::Windows;
                    None
                }
            },
            DisplayMode::Windows => None,
        }
    } else {
        None
    };

    let shutdown = Arc::new(AtomicBool::new(false));
    let (signal_tx, signal_rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = signal_tx.send(());
    })
    .context("cannot install the signal handler")?;

    let stats_interval = (config.supervision.stats_interval_seconds > 0)
        .then(|| Duration::from_secs(config.supervision.stats_interval_seconds));
    let mut tasks = Vec::new();
    for camera in config.cameras.clone() {
        tasks.push(spawn_camera_with_options_and_index(
            camera,
            Arc::clone(&detector),
            output.clone(),
            config.pipeline.clone(),
            Duration::from_secs(config.supervision.stall_timeout_seconds),
            Arc::clone(&shutdown),
            CameraRuntimeOptions {
                stats_interval,
                events: Some(events.clone()),
                metrics_enabled: config.metrics.enabled,
                motion: config.motion.clone(),
                tracking: config.tracking.clone(),
            },
            config.index.enabled,
        ));
    }

    loop {
        match signal_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(()) => {
                shutdown.store(true, Ordering::SeqCst);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut display_failed = false;
                if let Some(active) = display.as_ref() {
                    match active.poll_event(Duration::from_millis(1)) {
                        Ok(Some(PipelineEvent::Error(error))) => {
                            eprintln!("pharus: display stopped: {error}");
                            let _ = events.try_send(DaemonEvent::Error {
                                camera_id: None,
                                message: format!("display stopped: {error}"),
                            });
                            display_failed = true;
                        }
                        Ok(Some(PipelineEvent::Eos)) => {
                            eprintln!("pharus: display stopped at end of stream");
                            let _ = events.try_send(DaemonEvent::Error {
                                camera_id: None,
                                message: "display stopped at end of stream".to_string(),
                            });
                            display_failed = true;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            eprintln!("pharus: display supervision failed: {error:#}");
                            let _ = events.try_send(DaemonEvent::Error {
                                camera_id: None,
                                message: format!("display supervision failed: {error:#}"),
                            });
                            display_failed = true;
                        }
                    }
                }
                if display_failed {
                    if let Some(active) = display.take() {
                        active.stop();
                    }
                }
                if tasks.iter().all(|task| task.handle.is_finished()) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    shutdown.store(true, Ordering::SeqCst);
    if let Some(server) = api_server {
        server.stop();
    }
    if let Some(server) = metrics_server {
        server.stop();
    }
    for task in tasks {
        if let Err(error) = task.handle.join() {
            eprintln!("pharus[{}]: supervisor thread panicked: {error:?}", task.id);
        }
    }
    event_consumer.stop();
    if let Some(index) = index_service {
        index.stop();
    }
    if let Some(display) = display.take() {
        display.stop();
    }

    Ok(())
}
