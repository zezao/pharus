use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use gstreamer as gst;

use pharus::{spawn_camera, Config};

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
    let detector = Arc::new(pharus::resolve_detector(&config.detector)?);
    pharus::pipeline::preflight_detector(&detector)
        .context("the configured detector is not usable")?;
    fs::create_dir_all(&config.output.root)
        .with_context(|| format!("cannot create {}", config.output.root.display()))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let (signal_tx, signal_rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = signal_tx.send(());
    })
    .context("cannot install the signal handler")?;

    let mut tasks = Vec::new();
    for camera in config.cameras.clone() {
        tasks.push(spawn_camera(
            camera,
            Arc::clone(&detector),
            config.output.clone(),
            config.pipeline.clone(),
            Duration::from_secs(config.supervision.stall_timeout_seconds),
            Arc::clone(&shutdown),
        ));
    }

    loop {
        match signal_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(()) => {
                shutdown.store(true, Ordering::SeqCst);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if tasks.iter().all(|task| task.handle.is_finished()) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    shutdown.store(true, Ordering::SeqCst);
    for task in tasks {
        if let Err(error) = task.handle.join() {
            eprintln!("pharus[{}]: supervisor thread panicked: {error:?}", task.id);
        }
    }

    Ok(())
}
