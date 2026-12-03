//! `weebshot-infer`: runs weebshot's optional ONNX models out of process.
//!
//! ```text
//! weebshot-infer probe
//! weebshot-infer verify <model-dir>
//! weebshot-infer run --model <model-dir> --input <file|dir> --output <file|dir>
//!                    [--fill transparent|#rrggbb] [--mask <file|dir>] [--backend auto|webgpu|cpu]
//! ```
//!
//! Machine-readable lines go to stdout as `key=value` (`backend=`, `progress=<done>/<total>`,
//! `log=` for informational messages); `probe` prints one JSON object. Warnings and errors go
//! to stderr. A directory input processes every
//! PNG/JPEG/WebP in it in name order and writes PNGs with the same stems, loading the model once.

#[cfg(feature = "webgpu")]
mod adapter;
mod manifest;
mod matte;

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc::sync_channel,
    time::Instant,
};

use anyhow::{Context, Result, bail};
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader};
use manifest::{Manifest, Task};
use matte::Fill;
use ort::{
    ep,
    session::{Session, builder::AutoDevicePolicy},
    value::Tensor,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Auto,
    WebGpu,
    Cpu,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("probe") => probe(),
        Some("verify") => match &args[1..] {
            [dir] => verify(Path::new(dir)),
            _ => Err(anyhow::anyhow!("usage: weebshot-infer verify <model-dir>")),
        },
        Some("run") => RunArgs::parse(&args[1..]).and_then(|a| run(&a)),
        Some("--version") => {
            println!("weebshot-infer {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(anyhow::anyhow!(
            "usage: weebshot-infer probe | verify <model-dir> | run --model <dir> --input <path> \
             --output <path> [--fill transparent|#rrggbb] [--mask <path>] [--backend auto|webgpu|cpu]"
        )),
    };
    if let Err(error) = result {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn emit(line: impl std::fmt::Display) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn probe() -> Result<()> {
    let mut backends = Vec::new();
    if cfg!(feature = "webgpu") {
        backends.push("webgpu");
    }
    backends.push("cpu");
    emit(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "backends": backends,
        "gpu": gpu_adapter().map(|(name, kind)| serde_json::json!({ "name": name, "type": kind })),
        "tasks": ["matte"],
    }));
    Ok(())
}

fn verify(dir: &Path) -> Result<()> {
    let manifest = Manifest::load(dir)?;
    let mut last = 0;
    manifest.verify(dir, |done, total| {
        // Every ~16 MiB is plenty for a progress bar.
        if done - last >= 16 << 20 || done == total {
            last = done;
            emit(format_args!("progress={done}/{total}"));
        }
    })?;
    emit("ok");
    Ok(())
}

struct RunArgs {
    model: PathBuf,
    input: PathBuf,
    output: PathBuf,
    mask: Option<PathBuf>,
    fill: Fill,
    backend: Backend,
}

impl RunArgs {
    fn parse(args: &[String]) -> Result<Self> {
        let (mut model, mut input, mut output, mut mask) = (None, None, None, None);
        let (mut fill, mut backend) = (Fill::Transparent, Backend::Auto);
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let mut value = || it.next().with_context(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "--model" => model = Some(PathBuf::from(value()?)),
                "--input" => input = Some(PathBuf::from(value()?)),
                "--output" => output = Some(PathBuf::from(value()?)),
                "--mask" => mask = Some(PathBuf::from(value()?)),
                "--fill" => fill = value()?.parse()?,
                "--backend" => {
                    backend = match value()?.as_str() {
                        "auto" => Backend::Auto,
                        "webgpu" | "gpu" => Backend::WebGpu,
                        "cpu" => Backend::Cpu,
                        other => bail!("unknown backend {other:?}"),
                    }
                }
                other => bail!("unknown argument {other:?}"),
            }
        }
        Ok(Self {
            model: model.context("--model is required")?,
            input: input.context("--input is required")?,
            output: output.context("--output is required")?,
            mask,
            fill,
            backend,
        })
    }
}

/// Decode and apply EXIF orientation (matches `ImageOps.exif_transpose`).
fn load_image(path: &Path) -> Result<DynamicImage> {
    let mut decoder = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .with_guessed_format()?
        .into_decoder()
        .with_context(|| format!("decoding {}", path.display()))?;
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// `(input, output, mask)` path triples.
fn plan(args: &RunArgs) -> Result<Vec<(PathBuf, PathBuf, Option<PathBuf>)>> {
    if !args.input.is_dir() {
        return Ok(vec![(
            args.input.clone(),
            args.output.clone(),
            args.mask.clone(),
        )]);
    }
    let mut inputs: Vec<PathBuf> = std::fs::read_dir(&args.input)
        .with_context(|| format!("reading {}", args.input.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    ["png", "jpg", "jpeg", "webp"].contains(&e.to_ascii_lowercase().as_str())
                })
        })
        .collect();
    inputs.sort();
    if inputs.is_empty() {
        bail!("no images in {}", args.input.display());
    }
    std::fs::create_dir_all(&args.output)?;
    if let Some(mask) = &args.mask {
        std::fs::create_dir_all(mask)?;
    }
    Ok(inputs
        .into_iter()
        .map(|input| {
            let name = Path::new(input.file_stem().unwrap()).with_extension("png");
            let output = args.output.join(&name);
            let mask = args.mask.as_ref().map(|m| m.join(&name));
            (input, output, mask)
        })
        .collect())
}

fn session(env: &ort::environment::Environment, model: &Path, gpu: bool) -> Result<Session> {
    let verbose = std::env::var_os("WEEBSHOT_INFER_VERBOSE").is_some();
    // Builder methods return ort::Error<SessionBuilder>, which isn't Send; strip the builder.
    let mut builder = Session::builder(env)?;
    if verbose {
        builder = builder
            .with_log_level(ort::logging::LogLevel::Verbose)
            .map_err(ort::Error::<()>::from)?;
    }
    if gpu {
        builder = builder
            .with_execution_providers([gpu_ep().error_on_failure()])
            .map_err(ort::Error::<()>::from)?;
    } else {
        // ort's default device policy prefers efficiency, which on macOS splits the graph into
        // ~100 CoreML partitions: 17 GB of memory and 20x slower than the plain CPU provider.
        builder = builder
            .with_auto_device(AutoDevicePolicy::PreferCPU)
            .map_err(ort::Error::<()>::from)?;
    }
    Ok(builder.commit_from_file(model)?)
}

/// The WebGPU adapter's name and kind (`discrete`, `integrated`, `software`, `unknown`).
#[cfg(feature = "webgpu")]
fn gpu_adapter() -> Option<(String, &'static str)> {
    adapter::default_adapter().map(|a| (a.name, a.kind.as_str()))
}

#[cfg(not(feature = "webgpu"))]
fn gpu_adapter() -> Option<(String, &'static str)> {
    None
}

#[cfg(feature = "webgpu")]
fn gpu_ep() -> ep::ExecutionProviderDispatch {
    ep::WebGPU::default().build()
}

#[cfg(not(feature = "webgpu"))]
fn gpu_ep() -> ep::ExecutionProviderDispatch {
    ep::CPU::default().build()
}

fn infer(session: &mut Session, manifest: &Manifest, chw: Vec<f32>) -> Result<Vec<f32>> {
    let n = manifest.input.size as usize;
    let tensor = Tensor::from_array(([1usize, 3, n, n], chw))?;
    let outputs = session.run(ort::inputs![manifest.input.name.as_str() => tensor])?;
    let (shape, data) = outputs[manifest.output.name.as_str()].try_extract_tensor::<f32>()?;
    if shape.as_ref() != [1, 1, n as i64, n as i64] {
        bail!("unexpected output shape {shape:?}");
    }
    Ok(data.to_vec())
}

fn run(args: &RunArgs) -> Result<()> {
    let manifest = Manifest::load(&args.model)?;
    let Task::Matte = manifest.task;
    let jobs = plan(args)?;
    let total = jobs.len();
    let n = manifest.input.size as usize;

    let t = Instant::now();
    let verbose = std::env::var_os("WEEBSHOT_INFER_VERBOSE").is_some();
    let mut env = ort::init().with_name("weebshot-infer");
    if verbose {
        env = env.with_logger(std::sync::Arc::new(|lvl, cat, _, _, msg| {
            eprintln!("[ort {lvl:?} {cat}] {msg}")
        }));
    }
    let env = env.build()?;
    let model = manifest.model_path(&args.model);
    let mut want_gpu = args.backend != Backend::Cpu && cfg!(feature = "webgpu");
    if args.backend == Backend::WebGpu && !cfg!(feature = "webgpu") {
        bail!("this build of weebshot-infer has no WebGPU backend");
    }
    if want_gpu {
        // A software adapter is many times slower than the CPU backend: auto skips it.
        match gpu_adapter() {
            Some((name, "software")) => {
                if args.backend == Backend::Auto {
                    emit(format_args!(
                        "log=GPU is a software renderer ({name}), using CPU"
                    ));
                    want_gpu = false;
                } else {
                    eprintln!("warning: GPU is a software renderer ({name}), expect it to be slow");
                }
            }
            Some((name, _)) => emit(format_args!("log=GPU: {name}")),
            None if args.backend == Backend::Auto => {
                emit("log=No WebGPU adapter, using CPU");
                want_gpu = false;
            }
            None => {}
        }
    }
    let (mut session, mut gpu) = match session(&env, &model, want_gpu) {
        Ok(s) => (s, want_gpu),
        Err(e) if want_gpu && args.backend == Backend::Auto => {
            eprintln!("WebGPU unavailable, using CPU: {e:#}");
            (session(&env, &model, false)?, false)
        }
        Err(e) => return Err(e),
    };
    emit(format_args!(
        "log={} session ready in {:.2?}",
        manifest.id,
        t.elapsed()
    ));
    emit(format_args!(
        "backend={}",
        if gpu { "webgpu" } else { "cpu" }
    ));

    // Decode + preprocess and postprocess + encode run on their own threads, so the model is
    // the only thing on the critical path for image sequences.
    let (in_tx, in_rx) =
        sync_channel::<Result<(DynamicImage, Vec<f32>, PathBuf, Option<PathBuf>)>>(2);
    let (out_tx, out_rx) = sync_channel::<(DynamicImage, Vec<f32>, PathBuf, Option<PathBuf>)>(2);
    let fill = args.fill;
    std::thread::scope(|scope| -> Result<()> {
        scope.spawn(move || {
            for (input, output, mask) in jobs {
                let item = load_image(&input).map(|img| {
                    let chw = matte::preprocess(&img.to_rgb8(), n);
                    (img, chw, output, mask)
                });
                let failed = item.is_err();
                if in_tx.send(item).is_err() || failed {
                    break;
                }
            }
        });
        let writer = scope.spawn(move || -> Result<()> {
            for (done, (img, alpha, output, mask_path)) in out_rx.into_iter().enumerate() {
                let (w, h) = (img.width() as usize, img.height() as usize);
                let mask = matte::resize_mask(&alpha, n, n, w, h);
                matte::composite(&img, &mask, fill)
                    .save(&output)
                    .with_context(|| format!("writing {}", output.display()))?;
                if let Some(path) = mask_path {
                    GrayImage::from_raw(w as u32, h as u32, mask)
                        .unwrap()
                        .save(&path)
                        .with_context(|| format!("writing {}", path.display()))?;
                }
                emit(format_args!("progress={}/{total}", done + 1));
            }
            Ok(())
        });
        for (i, item) in in_rx.into_iter().enumerate() {
            let (img, chw, output, mask) = item?;
            let alpha = match infer(&mut session, &manifest, chw.clone()) {
                Ok(a) => a,
                // Some GPU failures only show up on the first run, not at session creation, and
                // the device can also be lost partway through a long clip (a driver reset or
                // timeout, typically on Windows). Finish on the CPU rather than failing the job.
                Err(e) if gpu && args.backend == Backend::Auto => {
                    eprintln!("WebGPU failed, using CPU: {e:#}");
                    if i > 0 {
                        emit(format_args!(
                            "log=GPU failed after {i} frame(s), finishing on the CPU"
                        ));
                    }
                    session = self::session(&env, &model, false)?;
                    gpu = false;
                    emit("backend=cpu");
                    infer(&mut session, &manifest, chw)?
                }
                Err(e) => return Err(e),
            };
            if out_tx.send((img, alpha, output, mask)).is_err() {
                break; // the writer failed; its error is reported below
            }
        }
        drop(out_tx);
        writer.join().expect("writer thread panicked")
    })?;
    emit(format_args!(
        "log={total} image(s) in {:.2?} on {}",
        t.elapsed(),
        if gpu { "WebGPU" } else { "CPU" }
    ));
    Ok(())
}
