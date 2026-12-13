use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::config::{CameraConfig, OutputConfig};
use crate::pipeline::{quote_gst, PipelineEvent, PipelineRunner};

const DISPLAY_QUEUE: &str =
    "queue leaky=downstream max-size-buffers=5 max-size-bytes=0 max-size-time=0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileLayout {
    pub columns: u32,
    pub rows: u32,
    pub cell_width: u32,
    pub cell_height: u32,
}

impl TileLayout {
    pub fn width(self) -> u32 {
        self.columns * self.cell_width
    }

    pub fn height(self) -> u32 {
        self.rows * self.cell_height
    }
}

pub fn tile_layout(cameras: &[CameraConfig], columns: Option<u32>) -> Result<TileLayout> {
    let count = u32::try_from(cameras.len()).context("too many cameras for the tiled display")?;
    if count == 0 {
        bail!("the tiled display needs at least one camera");
    }
    let cell_width = cameras
        .iter()
        .map(|camera| camera.width)
        .max()
        .context("the tiled display has no camera size")?;
    let cell_height = cameras
        .iter()
        .map(|camera| camera.height)
        .max()
        .context("the tiled display has no camera size")?;
    let columns = columns
        .unwrap_or_else(|| (count as f64).sqrt().ceil() as u32)
        .clamp(1, count);
    let rows = count.div_ceil(columns);
    columns
        .checked_mul(cell_width)
        .context("the tiled display width is too large")?;
    rows.checked_mul(cell_height)
        .context("the tiled display height is too large")?;
    Ok(TileLayout {
        columns,
        rows,
        cell_width,
        cell_height,
    })
}

pub fn render_display_pipeline(
    cameras: &[CameraConfig],
    sink: &str,
    columns: Option<u32>,
) -> Result<String> {
    let layout = tile_layout(cameras, columns)?;
    let mut branches = Vec::with_capacity(cameras.len());
    let mut pad_properties = Vec::with_capacity(cameras.len());
    for (index, camera) in cameras.iter().enumerate() {
        let x = (index as u32 % layout.columns) * layout.cell_width;
        let y = (index as u32 / layout.columns) * layout.cell_height;
        pad_properties.push(format!(
            "sink_{index}::xpos={x} sink_{index}::ypos={y} \
             sink_{index}::width={width} sink_{index}::height={height} \
             sink_{index}::zorder={index}",
            width = layout.cell_width,
            height = layout.cell_height,
        ));
        branches.push(format!(
            "intervideosrc channel={channel} automatic-eos=false ! {DISPLAY_QUEUE} \
             ! videoscale n-threads=1 \
             ! video/x-raw,width={width},height={height} ! comp.sink_{index}",
            channel = quote_gst(&camera.id),
            width = layout.cell_width,
            height = layout.cell_height,
        ));
    }

    Ok(format!(
        "compositor name=comp background=black {pads} \
         ! video/x-raw,width={width},height={height} ! videoconvert n-threads=1 \
         ! {sink} sync=false\n{branches}",
        pads = pad_properties.join(" "),
        width = layout.width(),
        height = layout.height(),
        branches = branches.join("\n"),
    ))
}

pub struct DisplayPipeline {
    runner: PipelineRunner,
}

impl DisplayPipeline {
    pub fn start(cameras: &[CameraConfig], output: &OutputConfig) -> Result<Self> {
        let description =
            render_display_pipeline(cameras, &output.display_sink, output.display_columns)?;
        let runner = PipelineRunner::build(&description)
            .context("cannot build the tiled display pipeline")?;
        runner
            .play()
            .context("cannot start the tiled display pipeline")?;
        Ok(Self { runner })
    }

    pub fn poll_event(&self, timeout: Duration) -> Result<Option<PipelineEvent>> {
        self.runner.poll_event(timeout)
    }

    pub fn stop(&self) {
        self.runner.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(id: &str, width: u32, height: u32) -> CameraConfig {
        CameraConfig {
            id: id.to_string(),
            uri: format!("file:///tmp/{id}.mp4"),
            detect_fps: 5,
            width,
            height,
            loop_: false,
        }
    }

    #[test]
    fn two_cameras_are_side_by_side() {
        let cameras = [camera("cam0", 640, 360), camera("cam1", 640, 360)];
        let layout = tile_layout(&cameras, None).unwrap();
        assert_eq!(
            layout,
            TileLayout {
                columns: 2,
                rows: 1,
                cell_width: 640,
                cell_height: 360,
            }
        );
        assert_eq!(layout.width(), 1280);
        assert_eq!(layout.height(), 360);
    }

    #[test]
    fn three_cameras_use_a_two_by_two_grid() {
        let cameras = [
            camera("cam0", 640, 360),
            camera("cam1", 640, 360),
            camera("cam2", 320, 240),
        ];
        let layout = tile_layout(&cameras, None).unwrap();
        assert_eq!(layout.columns, 2);
        assert_eq!(layout.rows, 2);
        assert_eq!(layout.cell_width, 640);
        assert_eq!(layout.cell_height, 360);
    }

    #[test]
    fn explicit_columns_are_capped_at_the_camera_count() {
        let cameras = [camera("cam0", 640, 360), camera("cam1", 640, 360)];
        let layout = tile_layout(&cameras, Some(4)).unwrap();
        assert_eq!(layout.columns, 2);
        assert_eq!(layout.rows, 1);
    }

    #[test]
    fn rendered_display_uses_intervideo_sources_and_one_sink() {
        let cameras = [camera("cam0", 640, 360), camera("cam1", 640, 360)];
        let description = render_display_pipeline(&cameras, "ximagesink", None).unwrap();
        assert!(description.contains("compositor name=comp"));
        assert!(description.contains("intervideosrc channel=\"cam0\""));
        assert!(description.contains("intervideosrc channel=\"cam1\""));
        assert!(description.contains("sink_1::xpos=640"));
        assert!(description.contains("video/x-raw,width=1280,height=360"));
        assert!(description.contains("ximagesink sync=false"));
        assert_eq!(description.matches("ximagesink").count(), 1);
    }
}
