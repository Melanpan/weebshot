//! Jobs for the optional AI models, run by the `weebshot-infer` helper.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{
    ClipJob, Scratch, Step, SubSource, TempFiles, Tool, Tools, anime4k::Frame, publish_frames,
    run_steps, save_image_data, staging_parent,
};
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
    /// Every frame of the In→Out range.
    Range,
    Stitch,
}

/// What an In→Out range becomes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RangeOutput {
    /// VP9 with an alpha channel, and the source audio.
    #[default]
    Webm,
    Apng,
    Gif,
    /// Numbered PNGs in a new folder, named like PNG frame exports.
    Frames,
}

impl RangeOutput {
    pub const ALL: &[Self] = &[Self::Webm, Self::Apng, Self::Gif, Self::Frames];

    pub fn label(self) -> &'static str {
        match self {
            Self::Webm => "WebM",
            Self::Apng => "APNG",
            Self::Gif => "GIF",
            Self::Frames => "PNG frames",
        }
    }

    /// File extension, or `None` for a folder.
    pub fn ext(self) -> Option<&'static str> {
        match self {
            Self::Webm => Some("webm"),
            Self::Apng => Some("png"),
            Self::Gif => Some("gif"),
            Self::Frames => None,
        }
    }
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
    pub range_output: RangeOutput,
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
            range_output: RangeOutput::Webm,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Input {
    Frame(Frame),
    /// An image already on disk, e.g. a stitch result; the `Arc` keeps it alive.
    Image(Arc<crate::stitch::Artifact>),
    /// Any local image file (MCP).
    File(PathBuf),
    /// A PNG frames job for the range (its `output` is ignored) and what to make of it.
    Range {
        frames: Box<ClipJob>,
        format: RangeOutput,
    },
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

/// `shot.png` → `shot_mask.png`; a frames folder `clip` → `clip_mask`.
pub fn mask_path(output: &Path) -> PathBuf {
    let stem = output.file_stem().unwrap_or_default().to_string_lossy();
    if output.extension().is_some() {
        output.with_file_name(format!("{stem}_mask.png"))
    } else {
        output.with_file_name(format!("{stem}_mask"))
    }
}

/// Encode the numbered PNGs in `frames` at `fps`, with the clip's audio for WebM.
fn encode_step(
    frames: &Path,
    fps: f64,
    clip: &ClipJob,
    format: RangeOutput,
    alpha: bool,
    output: &Path,
) -> Option<Step> {
    let mut args: Vec<String> = [
        "-hide_banner",
        "-nostdin",
        "-y",
        "-loglevel",
        "warning",
        "-progress",
        "pipe:1",
        "-nostats",
        "-framerate",
    ]
    .map(String::from)
    .into();
    args.push(format!("{fps:.6}"));
    args.extend(["-start_number".into(), "0".into(), "-i".into()]);
    args.push(frames.join("%06d.png").to_string_lossy().into_owned());
    let audio = clip.audio_ff_index.filter(|_| format == RangeOutput::Webm);
    if let Some(index) = audio {
        args.extend([
            "-ss".into(),
            format!("{:.6}", clip.start),
            "-t".into(),
            format!("{:.6}", clip.end - clip.start),
            "-i".into(),
            clip.input.to_string_lossy().into_owned(),
            "-map".into(),
            "0:v".into(),
            "-map".into(),
            format!("1:{index}"),
        ]);
    }
    let codec: &[&str] = match format {
        RangeOutput::Frames => return None,
        RangeOutput::Webm => &[
            "-c:v",
            "libvpx-vp9",
            "-b:v",
            "0",
            "-crf",
            "30",
            "-row-mt",
            "1",
            "-auto-alt-ref",
            "0",
        ],
        RangeOutput::Apng => &["-plays", "0", "-f", "apng"],
        RangeOutput::Gif => &[
            "-filter_complex",
            "[0:v]split[a][b];[a]palettegen=reserve_transparent=1:stats_mode=diff[p];\
             [b][p]paletteuse=dither=bayer:bayer_scale=3:diff_mode=rectangle:alpha_threshold=128",
            "-loop",
            "0",
        ],
    };
    args.extend(codec.iter().map(|s| s.to_string()));
    if format == RangeOutput::Webm {
        let pix = if alpha { "yuva420p" } else { "yuv420p" };
        args.extend(["-pix_fmt".into(), pix.into()]);
        if audio.is_some() {
            args.extend(["-c:a", "libopus", "-b:a", "128k", "-shortest"].map(String::from));
        }
    }
    args.push(output.to_string_lossy().into_owned());
    Some(Step {
        tool: Tool::Ffmpeg,
        args,
        label: "Encoding",
        weight: 1.0,
        reports_progress: true,
    })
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
        if let Input::Range { frames, format } = &self.input {
            self.run_range(tools, id, frames, *format, cancel, report)?;
            return Ok(None);
        }
        let scratch = Scratch::new(&std::env::temp_dir(), id)?;
        let result = scratch.path.join("result.png");
        let mask = (self.mask && self.output.is_some()).then(|| scratch.path.join("mask.png"));
        let mut steps = Vec::new();
        let input = match &self.input {
            Input::Range { .. } => unreachable!(),
            Input::Image(artifact) => artifact.0.clone(),
            Input::File(path) => path.clone(),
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

/// The PNG frames job that decodes `start..end` of `input` for a model: sampled and sized
/// for what `format` becomes, following the clip settings in `s`. `output` is left empty.
#[allow(clippy::too_many_arguments)]
pub fn range_frames(
    s: &crate::settings::Settings,
    input: PathBuf,
    (start, end): (f64, f64),
    fps: f64,
    src_height: Option<u32>,
    audio_ff_index: Option<i64>,
    crop: Option<super::Crop>,
    format: RangeOutput,
) -> ClipJob {
    let (frame_step, max_height) = match format {
        RangeOutput::Frames => (s.frames.step(fps), s.frames.height),
        RangeOutput::Gif => (
            ((fps / f64::from(s.anim_fps.max(1))).round() as u32).max(1),
            s.anim_height,
        ),
        RangeOutput::Webm | RangeOutput::Apng => (1, s.max_height),
    };
    ClipJob {
        anime4k: Default::default(),
        input,
        start,
        end,
        format: super::ClipFormat::Frames,
        stream_copy: false,
        quality: s.quality,
        target_mb: None,
        audio_ff_index: audio_ff_index.filter(|_| s.include_audio && format == RangeOutput::Webm),
        subs: None,
        crop,
        max_height,
        src_height,
        max_fps: None,
        src_fps: Some(fps),
        fps: s.anim_fps,
        anim: s.anim,
        encoder: s.encoder.clone(),
        use_gifsicle: false,
        loop_count: 1,
        frame_step,
        frame_prefix: None,
        output: PathBuf::new(),
    }
}

impl Job {
    fn run_range(
        &self,
        tools: &Tools,
        id: u64,
        clip: &ClipJob,
        format: RangeOutput,
        cancel: &AtomicBool,
        report: impl Fn(f32, Option<f32>, &'static str),
    ) -> Result<()> {
        let output = self.output.as_deref().context("A range needs an output")?;
        let mask_output = self.mask.then(|| mask_path(output));
        for path in std::iter::once(output).chain(mask_output.as_deref()) {
            if path.exists() {
                bail!("Output already exists: {}", path.display());
            }
        }
        // Decoded frames are temporary; results are staged next to the output, so
        // publishing them is a rename.
        let scratch = Scratch::new(&std::env::temp_dir(), id)?;
        let staging = Scratch::new(staging_parent(output), id)?;
        let mut staged = clip.clone();
        SubSource::prepare(&mut staged.subs, &scratch)?;
        staged.output = scratch.path.join("frames");
        std::fs::create_dir(&staged.output)?;
        let tmp = TempFiles {
            passlog: scratch.path.join("pass"),
            palette: scratch.path.join("palette.png"),
        };
        let mut steps = staged.build_steps(&tmp)?;
        for step in &mut steps {
            step.label = "Decoding frames";
        }
        let results = staging.path.join("results");
        let masks = mask_output.as_ref().map(|_| staging.path.join("masks"));
        let mut infer = self.step(&staged.output, &results, masks.as_deref());
        // Weigh the bar by work: the model takes far longer per frame than decoding.
        infer.weight = 4.0 * clip.frame_count().max(1) as f32 / 24.0 + 1.0;
        steps.push(infer);
        let fps =
            clip.src_fps.filter(|f| *f > 0.0).unwrap_or(24.0) / f64::from(clip.frame_step.max(1));
        let encoded = format
            .ext()
            .map(|ext| staging.path.join(format!("result.{ext}")));
        if let Some(encoded) = &encoded {
            let alpha = self.fill == Fill::Transparent;
            steps.extend(encode_step(&results, fps, clip, format, alpha, encoded));
        }
        let duration = (clip.end - clip.start).max(0.001);
        run_steps(tools, duration, &steps, cancel, &report)?;
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }

        // Frame folders get source frame numbers, like Clip → PNG frames.
        let named = |dest: &Path, prefix: Option<String>| ClipJob {
            output: dest.to_path_buf(),
            frame_prefix: prefix,
            ..clip.clone()
        };
        match &encoded {
            None => {
                publish_frames(&results, &named(output, clip.frame_prefix.clone()), cancel)?;
            }
            Some(encoded) => {
                if output.exists() {
                    bail!("Output already exists: {}", output.display());
                }
                std::fs::rename(encoded, output)
                    .with_context(|| format!("Could not publish {}", output.display()))?;
            }
        }
        if let (Some(masks), Some(dest)) = (&masks, &mask_output) {
            publish_frames(masks, &named(dest, None), cancel)?;
        }
        Ok(())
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
    fn range_encoding_arguments() {
        let mut clip = super::super::ffmpeg::tests::job(super::super::ClipFormat::Frames);
        clip.audio_ff_index = Some(2);
        let frames = Path::new("/s/results");
        let out = Path::new("/o/clip.webm");
        let args = |format, alpha| {
            encode_step(frames, 23.976, &clip, format, alpha, out).map(|s| s.args.join(" "))
        };
        let webm = args(RangeOutput::Webm, true).unwrap();
        assert!(webm.contains("-framerate 23.976000 -start_number 0 -i /s/results/%06d.png"));
        assert!(webm.contains("-ss 83.500000 -t 10.000000"));
        assert!(webm.contains("-map 0:v -map 1:2"));
        assert!(webm.contains("-c:v libvpx-vp9") && webm.contains("-pix_fmt yuva420p"));
        assert!(webm.contains("-c:a libopus") && webm.ends_with("/o/clip.webm"));
        assert!(
            args(RangeOutput::Webm, false)
                .unwrap()
                .contains("-pix_fmt yuv420p ")
        );
        let gif = args(RangeOutput::Gif, true).unwrap();
        assert!(gif.contains("reserve_transparent=1") && !gif.contains("libopus"));
        assert!(!gif.contains("-map"));
        assert!(args(RangeOutput::Apng, true).unwrap().contains("-f apng"));
        assert!(args(RangeOutput::Frames, true).is_none());
        assert_eq!(
            mask_path(Path::new("/o/clip_cutout")),
            Path::new("/o/clip_cutout_mask")
        );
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
