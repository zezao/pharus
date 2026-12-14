//! Measure shared EdgeTPU contention with the Pharus pipeline.
//!
//! Builds the first N cameras of a Pharus TOML in one process, attaches pad
//! probes around each `tensor_filter` element, and reports the invoke latency
//! distribution, RSS, and CPU time. Used by Spike 0001.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

use pharus::{
    next_free_index, render_pipeline, resolve_detector, Config, OutputSpec, PipelineRunner,
};

#[derive(Default)]
struct Stats {
    latencies_us: Vec<u64>,
    arrivals: u64,
    outputs: u64,
    pending: HashMap<u64, Instant>,
}

struct CameraStats {
    id: String,
    detect_fps: u32,
    stats: Arc<Mutex<Stats>>,
}

fn main() -> Result<()> {
    let mut config_path = None;
    let mut cameras = usize::MAX;
    let mut warmup = Duration::from_secs(10);
    let mut duration = Duration::from_secs(60);

    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--config" => {
                config_path = Some(PathBuf::from(
                    arguments.next().context("--config needs a path")?,
                ));
            }
            "--cameras" => {
                cameras = arguments
                    .next()
                    .context("--cameras needs a count")?
                    .parse()
                    .context("--cameras must be an integer")?;
            }
            "--warmup" => {
                warmup = Duration::from_secs(
                    arguments
                        .next()
                        .context("--warmup needs seconds")?
                        .parse()
                        .context("--warmup must be an integer")?,
                );
            }
            "--duration" => {
                duration = Duration::from_secs(
                    arguments
                        .next()
                        .context("--duration needs seconds")?
                        .parse()
                        .context("--duration must be an integer")?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "usage: shared-detector --config PHARUS.toml [--cameras N]\n\
                     \x20      [--warmup SECONDS] [--duration SECONDS]"
                );
                return Ok(());
            }
            other => bail!("unknown argument {other:?}"),
        }
    }

    let config_path = config_path.context("--config is required")?;
    let config = Config::load(&config_path)?;
    let camera_count = cameras.min(config.cameras.len());
    if camera_count == 0 {
        bail!("the config has no cameras");
    }

    gst::init().context("cannot initialize GStreamer")?;
    let detector = Arc::new(resolve_detector(&config.detector)?);
    let mut runners = Vec::new();
    let mut stats = Vec::new();
    for camera in config.cameras.iter().take(camera_count) {
        let camera_dir = config.output.root.join(&camera.id);
        fs::create_dir_all(&camera_dir)
            .with_context(|| format!("cannot create {}", camera_dir.display()))?;
        let output = OutputSpec {
            root: config.output.root.clone(),
            jpeg_quality: config.output.jpeg_quality,
            naming: config.output.naming,
            start_index: next_free_index(&camera_dir)?,
            display: None,
            max_files: config.output.max_files_per_camera,
            cooldown_seconds: config.output.cooldown_seconds,
            metadata: config.output.metadata,
            label_filter: config.output.label_filter.clone(),
            raw_frames: config.output.raw_frames,
        };
        let description = render_pipeline(&detector, camera, &output, &config.pipeline)?;
        let runner = PipelineRunner::build(&description)
            .with_context(|| format!("cannot build the pipeline for {}", camera.id))?;
        let filter = runner
            .pipeline()
            .by_name("detector")
            .with_context(|| format!("{} has no detector element", camera.id))?;
        let camera_stats = Arc::new(Mutex::new(Stats::default()));
        attach_probes(&filter, Arc::clone(&camera_stats))?;
        runner
            .play()
            .with_context(|| format!("cannot start {}", camera.id))?;
        println!("camera {:>10}: {}", camera.id, camera.uri);
        runners.push(runner);
        stats.push(CameraStats {
            id: camera.id.clone(),
            detect_fps: camera.detect_fps,
            stats: camera_stats,
        });
    }

    println!(
        "warmup {} s, measure {} s, {} pipeline(s)",
        warmup.as_secs(),
        duration.as_secs(),
        camera_count
    );
    wait(&runners, warmup)?;

    for camera in &stats {
        let mut stats = camera.stats.lock().unwrap();
        stats.latencies_us.clear();
        stats.arrivals = 0;
        stats.outputs = 0;
    }
    let cpu_start = cpu_ticks();
    let measure_start = Instant::now();
    wait(&runners, duration)?;
    let elapsed = measure_start.elapsed();
    let cpu_end = cpu_ticks();
    for runner in &runners {
        runner.stop();
    }

    let mut all = Vec::new();
    for camera in &stats {
        let stats = camera.stats.lock().unwrap();
        let mut latencies = stats.latencies_us.clone();
        latencies.sort_unstable();
        all.extend_from_slice(&latencies);
        let expected = f64::from(camera.detect_fps) * elapsed.as_secs_f64();
        let share = if expected > 0.0 {
            100.0 * stats.outputs as f64 / expected
        } else {
            0.0
        };
        println!(
            "{:>10} arrivals={:>6} invocations={:>6} share={:>6.1}% \
             median={:>8.3} ms p95={:>8.3} ms max={:>8.3} ms",
            camera.id,
            stats.arrivals,
            stats.outputs,
            share,
            percentile(&latencies, 0.50) as f64 / 1000.0,
            percentile(&latencies, 0.95) as f64 / 1000.0,
            latencies.last().copied().unwrap_or(0) as f64 / 1000.0,
        );
    }

    all.sort_unstable();
    println!(
        "{:>10} invocations={:>6} median={:>8.3} ms p95={:>8.3} ms max={:>8.3} ms",
        "all",
        all.len(),
        percentile(&all, 0.50) as f64 / 1000.0,
        percentile(&all, 0.95) as f64 / 1000.0,
        all.last().copied().unwrap_or(0) as f64 / 1000.0,
    );

    let cpu_percent = match (cpu_start, cpu_end) {
        (Some(start), Some(end)) => {
            let ticks = end.saturating_sub(start) as f64;
            100.0 * ticks / 100.0 / elapsed.as_secs_f64()
        }
        _ => f64::NAN,
    };
    println!(
        "rss_kb={} hwm_kb={} cpu_percent={:.1}",
        status_kb("VmRSS:").unwrap_or(0),
        status_kb("VmHWM:").unwrap_or(0),
        cpu_percent
    );

    Ok(())
}

fn attach_probes(filter: &gst::Element, stats: Arc<Mutex<Stats>>) -> Result<()> {
    let sink = filter
        .static_pad("sink")
        .context("the detector has no sink pad")?;
    let src = filter
        .static_pad("src")
        .context("the detector has no src pad")?;

    let sink_stats = Arc::clone(&stats);
    let _ = sink.add_probe(gst::PadProbeType::BUFFER, move |_pad, info| {
        if let Some(buffer) = info.buffer() {
            if let Some(pts) = buffer.pts() {
                let mut stats = sink_stats.lock().unwrap();
                stats.arrivals += 1;
                stats.pending.insert(pts.nseconds(), Instant::now());
            }
        }
        gst::PadProbeReturn::Ok
    });

    let _ = src.add_probe(gst::PadProbeType::BUFFER, move |_pad, info| {
        if let Some(buffer) = info.buffer() {
            if let Some(pts) = buffer.pts() {
                let mut stats = stats.lock().unwrap();
                if let Some(start) = stats.pending.remove(&pts.nseconds()) {
                    stats
                        .latencies_us
                        .push(start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
                }
                stats.outputs += 1;
            }
        }
        gst::PadProbeReturn::Ok
    });

    Ok(())
}

fn wait(runners: &[PipelineRunner], duration: Duration) -> Result<()> {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        for runner in runners {
            if let Some(pharus::pipeline::PipelineEvent::Error(error)) =
                runner.poll_event(Duration::from_millis(10))?
            {
                bail!("pipeline error: {error}");
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn percentile(sorted: &[u64], fraction: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

fn status_kb(field: &str) -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        let value = line.strip_prefix(field)?.trim();
        value.strip_suffix(" kB")?.trim().parse().ok()
    })
}

fn cpu_ticks() -> Option<u64> {
    let stat = fs::read_to_string("/proc/self/stat").ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}
