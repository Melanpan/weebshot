//! Jobs for the optional AI models, run by the `weebshot-infer` helper.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::{Scratch, Step, SubSource, Tool, Tools, anime4k::Frame, run_steps, save_image_data};
use crate::models::ModelSpec;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    #[default]
    Auto,
    Gpu,
    Cpu,
}

impl Backend {
    pub const ALL: &[Self] = &[Self::Auto, Self::Gpu, Self::Cpu];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Gpu => "GPU (WebGPU)",
            Self::Cpu => "CPU",
        }
    }

    fn arg(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "webgpu",
            Self::Cpu => "cpu",
        }
    }
}

/// What goes behind the cut-out subject.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fill {
    #[default]
    Transparent,
    Color([u8; 3]),
}

impl Fill {
    fn arg(self) -> String {
        match self {
            Self::Transparent => "transparent".into(),
            Self::Color([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

/// Where the AI tab takes its input from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    #[default]
    Frame,
    Stitch,
}

/// The AI tab's choices, saved with the settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    /// Catalog id of the model to run.
    pub model: String,
    pub source: SourceKind,
    pub fill: Fill,
    /// The colour offered when switching from transparent to a solid fill.
    pub color: [u8; 3],
    /// Also save the mask as a greyscale PNG next to the result.
    pub mask: bool,
    pub backend: Backend,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            model: crate::models::catalog::BEN3.id.into(),
            source: SourceKind::Frame,
            fill: Fill::Transparent,
            color: [0, 255, 0],
            mask: false,
            backend: Backend::Auto,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Input {
    Frame(Frame),
    /// An image already on disk, e.g. a stitch result; the `Arc` keeps it alive.
    Image(Arc<crate::stitch::Artifact>),
}

#[derive(Clone, Debug)]
pub struct Job {
    pub spec: &'static ModelSpec,
    pub model_dir: PathBuf,
    /// The video the input came from; outputs never replace it.
    pub source_video: PathBuf,
    pub input: Input,
    pub fill: Fill,
    pub mask: bool,
    pub backend: Backend,
    /// A PNG to write, or `None` to hand the result back for the clipboard.
    pub output: Option<PathBuf>,
}

/// `shot.png` → `shot_mask.png`.
pub fn mask_path(output: &Path) -> PathBuf {
    let stem = output.file_stem().unwrap_or_default().to_string_lossy();
    output.with_file_name(format!("{stem}_mask.png"))
}

impl Job {
    pub fn label(&self) -> String {
        format!("{} ({})", self.spec.task.label(), self.spec.name)
    }

    fn step(&self, input: &Path, output: &Path, mask: Option<&Path>) -> Step {
        let mut args = vec![
            "run".into(),
            "--model".into(),
            self.model_dir.to_string_lossy().into_owned(),
            "--input".into(),
            input.to_string_lossy().into_owned(),
            "--output".into(),
            output.to_string_lossy().into_owned(),
            "--fill".into(),
            self.fill.arg(),
            "--backend".into(),
            self.backend.arg().into(),
        ];
        if let Some(mask) = mask {
            args.extend(["--mask".into(), mask.to_string_lossy().into_owned()]);
        }
        Step {
            tool: Tool::Infer,
            args,
            label: "Loading model",
            weight: 4.0,
            reports_progress: true,
        }
    }

    pub(super) fn run(
        &self,
        tools: &Tools,
        id: u64,
        cancel: &AtomicBool,
        report: impl Fn(f32, Option<f32>, &'static str),
    ) -> Result<Option<image::RgbaImage>> {
        let scratch = Scratch::new(&std::env::temp_dir(), id)?;
        let result = scratch.path.join("result.png");
        let mask = (self.mask && self.output.is_some()).then(|| scratch.path.join("mask.png"));
        let mut steps = Vec::new();
        let input = match &self.input {
            Input::Image(artifact) => artifact.0.clone(),
            Input::Frame(Frame::Captured(data)) => {
                let path = scratch.path.join("frame.png");
                std::fs::write(&path, data)?;
                path
            }
            Input::Frame(Frame::Extract(job)) => {
                let path = scratch.path.join("frame.png");
                let mut job = job.clone();
                job.output = path.clone();
                SubSource::prepare(&mut job.subs, &scratch)?;
                steps.push(Step {
                    tool: Tool::Ffmpeg,
                    args: job.args(),
                    label: "Preparing frame",
                    weight: 1.0,
                    reports_progress: false,
                });
                path
            }
        };
        steps.push(self.step(&input, &result, mask.as_deref()));
        run_steps(tools, 1.0, &steps, cancel, &report)?;

        let Some(destination) = &self.output else {
            let image = image::open(&result)?.into_rgba8();
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            return Ok(Some(image));
        };
        for path in [
            Some(destination.clone()),
            mask.as_ref().map(|_| mask_path(destination)),
        ]
        .into_iter()
        .flatten()
        {
            if path.exists() {
                bail!("Output already exists: {}", path.display());
            }
        }
        save_image_data(
            &std::fs::read(&result)?,
            destination,
            &self.source_video,
            id,
            cancel,
        )?;
        if let Some(mask) = &mask {
            save_image_data(
                &std::fs::read(mask)?,
                &mask_path(destination),
                &self.source_video,
                id,
                cancel,
            )?;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_arguments() {
        let job = Job {
            spec: &crate::models::catalog::BEN3,
            model_dir: "/m/ben3".into(),
            source_video: "/v.mkv".into(),
            input: Input::Frame(Frame::Captured(Arc::from(&[][..]))),
            fill: Fill::Color([0, 255, 16]),
            mask: true,
            backend: Backend::Gpu,
            output: Some("/out/a.png".into()),
        };
        let step = job.step(
            Path::new("/s/in.png"),
            Path::new("/s/out.png"),
            Some(Path::new("/s/m.png")),
        );
        assert_eq!(step.tool, Tool::Infer);
        assert_eq!(
            step.args,
            [
                "run",
                "--model",
                "/m/ben3",
                "--input",
                "/s/in.png",
                "--output",
                "/s/out.png",
                "--fill",
                "#00ff10",
                "--backend",
                "webgpu",
                "--mask",
                "/s/m.png"
            ]
        );
        assert_eq!(
            mask_path(Path::new("/out/a.png")),
            Path::new("/out/a_mask.png")
        );
        assert_eq!(Fill::Transparent.arg(), "transparent");
    }

    #[test]
    fn options_round_trip() {
        let options = Options {
            fill: Fill::Color([1, 2, 3]),
            mask: true,
            backend: Backend::Cpu,
            source: SourceKind::Stitch,
            ..Default::default()
        };
        let saved = serde_json::to_string(&options).unwrap();
        assert_eq!(serde_json::from_str::<Options>(&saved).unwrap(), options);
        assert_eq!(
            serde_json::from_str::<Options>("{}").unwrap(),
            Options::default()
        );
    }
}
