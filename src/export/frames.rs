//! Numbered PNG frame exports: options, file naming and publishing a staged folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

/// What a PNG frame export keeps (Capture → Clip → PNG frames).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameOptions {
    /// Keep every Nth source frame (1 = every frame).
    pub every: u32,
    /// Aim for about this many frames per second instead of `every`. Rounded to the
    /// nearest whole step, so every saved file is still an exact source frame.
    pub fps: Option<u32>,
    /// `None` = source resolution.
    pub height: Option<u32>,
}

impl Default for FrameOptions {
    fn default() -> Self {
        Self {
            every: 1,
            fps: None,
            height: None,
        }
    }
}

impl FrameOptions {
    /// Source frames between two saved frames.
    pub fn step(&self, src_fps: f64) -> u32 {
        match self.fps {
            Some(fps) if fps > 0 && src_fps > 0.0 => {
                (src_fps / f64::from(fps)).round().clamp(1.0, 10_000.0) as u32
            }
            _ => self.every.clamp(1, 10_000),
        }
    }

    /// About how many PNGs a range of `duration` seconds produces.
    pub fn estimate(&self, duration: f64, src_fps: f64) -> u64 {
        let frames = (duration.max(0.0) * src_fps.max(0.0)).round() as u64;
        frames.div_ceil(u64::from(self.step(src_fps)))
    }
}

/// `<prefix>_<frame>.png`, zero-padded so the files sort in order.
pub fn frame_name(prefix: &str, frame: u64) -> String {
    format!("{prefix}_{frame:06}.png")
}

/// Move every file of `staged` into the new folder `destination`, renamed by `name`
/// (which receives the staged file name). The folder is created here and must not
/// exist yet, so nothing that is already on disk is ever replaced. On failure the
/// folder and whatever was moved into it are removed again. Returns the new paths.
pub fn publish(
    staged: &Path,
    destination: &Path,
    cancel: &AtomicBool,
    mut name: impl FnMut(&str) -> Result<String>,
) -> Result<Vec<PathBuf>> {
    let mut files: Vec<_> = std::fs::read_dir(staged)
        .with_context(|| format!("Could not read {}", staged.display()))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    files.sort();
    if files.is_empty() {
        bail!("No frames were decoded in this range");
    }
    std::fs::create_dir(destination).with_context(|| {
        if destination.exists() {
            format!("Output already exists: {}", destination.display())
        } else {
            format!("Could not create {}", destination.display())
        }
    })?;
    let moved = (|| -> Result<Vec<PathBuf>> {
        let mut moved = Vec::with_capacity(files.len());
        for file in &files {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let staged_name = file
                .file_name()
                .and_then(|n| n.to_str())
                .context("Unexpected file name in staging folder")?;
            let target = destination.join(name(staged_name)?);
            std::fs::rename(file, &target)
                .with_context(|| format!("Could not publish {}", target.display()))?;
            moved.push(target);
        }
        Ok(moved)
    })();
    if moved.is_err() {
        let _ = std::fs::remove_dir_all(destination);
    }
    moved
}

/// Total size of the files directly inside `dir`.
pub fn folder_size(dir: &Path) -> Option<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).ok()? {
        let metadata = entry.ok()?.metadata().ok()?;
        if metadata.is_file() {
            total += metadata.len();
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_from_every_or_target_fps() {
        let ntsc = 24000.0 / 1001.0;
        let mut o = FrameOptions::default();
        assert_eq!(o.step(ntsc), 1);
        o.every = 3;
        assert_eq!(o.step(ntsc), 3);
        o.every = 0;
        assert_eq!(o.step(ntsc), 1, "0 is treated as every frame");
        o.fps = Some(12);
        assert_eq!(o.step(ntsc), 2, "fps wins over every");
        o.fps = Some(8);
        assert_eq!(o.step(ntsc), 3);
        o.fps = Some(60);
        assert_eq!(o.step(ntsc), 1, "never repeats frames");
        o.fps = Some(1);
        assert_eq!(o.step(ntsc), 24);
    }

    #[test]
    fn estimate_rounds_up() {
        let o = FrameOptions {
            every: 2,
            ..Default::default()
        };
        assert_eq!(o.estimate(1.0, 24.0), 12);
        assert_eq!(o.estimate(1.0 + 1.0 / 24.0, 24.0), 13);
        assert_eq!(FrameOptions::default().estimate(0.0, 24.0), 0);
    }

    #[test]
    fn names_sort_in_frame_order() {
        assert_eq!(frame_name("ep_01", 42), "ep_01_000042.png");
        assert_eq!(frame_name("ep", 1_234_567), "ep_1234567.png");
    }

    fn scratch() -> crate::export::Scratch {
        crate::export::Scratch::new(&std::env::temp_dir(), 778_000).unwrap()
    }

    #[test]
    fn publish_moves_and_renames_into_a_new_folder() {
        let root = scratch();
        let staged = root.path.join("staged");
        std::fs::create_dir(&staged).unwrap();
        for n in [1, 0, 2] {
            std::fs::write(staged.join(format!("{n:06}.png")), [n]).unwrap();
        }
        let destination = root.path.join("out");
        let published = publish(&staged, &destination, &AtomicBool::new(false), |name| {
            let n: u64 = name.trim_end_matches(".png").parse()?;
            Ok(frame_name("clip", 100 + n * 2))
        })
        .unwrap();
        let names: Vec<_> = published
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["clip_000100.png", "clip_000102.png", "clip_000104.png"]
        );
        assert_eq!(
            std::fs::read(destination.join("clip_000104.png")).unwrap(),
            [2]
        );
        assert_eq!(std::fs::read_dir(&staged).unwrap().count(), 0);
        assert_eq!(folder_size(&destination), Some(3));
    }

    #[test]
    fn publish_never_writes_into_an_existing_folder() {
        let root = scratch();
        let staged = root.path.join("staged");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("000000.png"), b"new").unwrap();
        let destination = root.path.join("out");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("keep.png"), b"old").unwrap();
        let error = publish(&staged, &destination, &AtomicBool::new(false), |n| {
            Ok(n.to_owned())
        })
        .unwrap_err();
        assert!(
            error.to_string().starts_with("Output already exists"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(destination.join("keep.png")).unwrap(), b"old");
        assert!(staged.join("000000.png").exists());
    }

    #[test]
    fn publish_cleans_up_after_a_failure() {
        let root = scratch();
        let staged = root.path.join("staged");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("a.png"), b"a").unwrap();
        std::fs::write(staged.join("b.png"), b"b").unwrap();
        let destination = root.path.join("out");
        let result = publish(&staged, &destination, &AtomicBool::new(false), |name| {
            if name == "b.png" {
                bail!("boom")
            }
            Ok(name.to_owned())
        });
        assert!(result.is_err());
        assert!(!destination.exists());
    }

    #[test]
    fn publish_rejects_an_empty_range() {
        let root = scratch();
        let staged = root.path.join("staged");
        std::fs::create_dir(&staged).unwrap();
        let destination = root.path.join("out");
        assert!(
            publish(&staged, &destination, &AtomicBool::new(false), |n| Ok(
                n.into()
            ))
            .is_err()
        );
        assert!(!destination.exists());
    }
}
