//! Save the source frames a stitch used as PNGs, with where the stitch placed them,
//! so they can be stitched or fixed by hand in other tools.
use super::{Recipe, check_cancel, decode, png, selected_frames};
use anyhow::{Context, Result};
use image::RgbaImage;
use serde_json::json;
use std::{fmt, path::Path, path::PathBuf, sync::Arc, sync::atomic::AtomicBool};

/// Name of the placement manifest written next to the frames.
pub const MANIFEST: &str = "frames.json";

#[derive(Clone)]
pub struct FramesJob {
    pub recipe: Arc<Recipe>,
    pub included: Vec<bool>,
    /// A new folder for the frames and [`MANIFEST`].
    pub output: PathBuf,
    /// File names start with this; `None` = the output folder's name.
    pub prefix: Option<String>,
}

impl fmt::Debug for FramesJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FramesJob")
            .field("input", &self.recipe.input)
            .field("included", &self.included)
            .field("output", &self.output)
            .finish()
    }
}

impl FramesJob {
    pub fn prefix(&self) -> String {
        self.prefix.clone().unwrap_or_else(|| {
            self.output
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "frame".into())
        })
    }

    /// Covered time range of the included frames.
    pub fn range(&self) -> Option<(f64, f64)> {
        let mut times = self
            .recipe
            .frames
            .iter()
            .zip(&self.included)
            .filter(|(_, on)| **on)
            .map(|(f, _)| f.time);
        let first = times.next()?;
        Some((first, times.next_back().unwrap_or(first)))
    }
}

/// `<prefix>_<time>.png`, using the same time tags as other Weebshot file names.
fn file_name(prefix: &str, time: f64) -> String {
    format!("{prefix}_{}.png", crate::util::time_tag(time))
}

/// Decode the included frames at native resolution into `folder` (which must exist),
/// one PNG per frame, plus [`MANIFEST`] describing each frame's placement.
pub fn save(
    ffmpeg: &Path,
    job: &FramesJob,
    folder: &Path,
    cancel: &AtomicBool,
    report: impl Fn(f32, &'static str),
) -> Result<()> {
    let recipe = &job.recipe;
    let selected = selected_frames(recipe, &job.included)?;
    let prefix = job.prefix();
    let indices: Vec<_> = selected.iter().map(|f| f.sample).collect();
    // Placement on the stitch canvas: top-left corner relative to the frame
    // furthest up and to the left, the way the translation methods compose.
    let min_x = selected.iter().map(|f| f.position.x).min().unwrap_or(0);
    let min_y = selected.iter().map(|f| f.position.y).min().unwrap_or(0);
    let mut entries = Vec::with_capacity(selected.len());
    report(0.0, "Saving stitch frames");
    decode::selected_frames(
        ffmpeg,
        &recipe.input,
        recipe.start,
        recipe.end,
        recipe.fps,
        &indices,
        recipe.native,
        cancel,
        |n, rgb| {
            check_cancel(cancel)?;
            let frame = selected[n];
            let name = file_name(&prefix, frame.time);
            let rgba = RgbaImage::from_fn(rgb.width(), rgb.height(), |x, y| {
                let [r, g, b] = rgb.get_pixel(x, y).0;
                image::Rgba([r, g, b, 255])
            });
            png::save(&rgba, &folder.join(&name), recipe.aspect, cancel)
                .with_context(|| format!("Could not write {name}"))?;
            entries.push(json!({
                "file": name,
                "time_seconds": frame.time,
                "x": frame.position.x - min_x,
                "y": frame.position.y - min_y,
                "scale": frame.scale,
                "rotated": frame.pose.is_some_and(|p| p.rotated()),
            }));
            report(
                (n + 1) as f32 / selected.len() as f32 * 0.95,
                "Saving stitch frames",
            );
            Ok(())
        },
    )?;
    check_cancel(cancel)?;
    let manifest = json!({
        "source": recipe.input,
        "method": recipe.method,
        "forced": recipe.forced,
        "frame_size": [recipe.native.0, recipe.native.1],
        "pixel_aspect": [recipe.aspect.0, recipe.aspect.1],
        "range_seconds": job.range().map(|(a, b)| [a, b]),
        "placement": if recipe.split.is_some() || recipe.method == super::Method::LayeredMotion {
            "x/y place the frame's main layer; this stitch also aligned a second layer separately, so expect to adjust by hand"
        } else if recipe.method == super::Method::ShiftAndScale {
            "x/y are the frame's top-left in source pixels before scale and rotation are applied"
        } else {
            "x/y are each frame's top-left corner on the stitch canvas, in source pixels"
        },
        "frames": entries,
    });
    std::fs::write(folder.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
    report(1.0, "Saving stitch frames");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_use_time_tags() {
        assert_eq!(file_name("ep", 83.456), "ep_01m23s456.png");
    }
}
