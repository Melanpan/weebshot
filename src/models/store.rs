//! Installed models: one folder per model under a per-user data directory.

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, bail};

use super::catalog::ModelSpec;
use crate::{
    export::{Scratch, hide_console},
    log,
};

/// `%LOCALAPPDATA%\weebshot\models`, `~/Library/Application Support/weebshot/models`, or
/// `$XDG_DATA_HOME/weebshot/models` (default `~/.local/share`).
pub fn default_root() -> PathBuf {
    let env = |key| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let home = || env("HOME").unwrap_or_default();
    let base = if cfg!(windows) {
        env("LOCALAPPDATA").unwrap_or_else(std::env::temp_dir)
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else {
        env("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"))
    };
    base.join("weebshot").join("models")
}

/// The model store: `custom` (from settings) or the default.
pub fn root(custom: Option<&Path>) -> PathBuf {
    custom.map(Path::to_path_buf).unwrap_or_else(default_root)
}

pub fn dir(root: &Path, spec: &ModelSpec) -> PathBuf {
    root.join(spec.id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    Installed,
    /// The folder exists but files are missing or the wrong size.
    Damaged,
}

/// A cheap check (sizes only); `weebshot-infer verify` hashes the files at install time.
pub fn status(root: &Path, spec: &ModelSpec) -> Status {
    let dir = dir(root, spec);
    if !dir.is_dir() {
        return Status::NotInstalled;
    }
    let complete = dir.join("manifest.json").is_file()
        && spec.files.iter().all(|f| {
            std::fs::metadata(dir.join(f.name)).is_ok_and(|m| m.is_file() && m.len() == f.size)
        });
    if complete {
        Status::Installed
    } else {
        Status::Damaged
    }
}

pub fn remove(root: &Path, spec: &ModelSpec) -> Result<()> {
    let dir = dir(root, spec);
    log::info("models", format!("removing {}", dir.display()));
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Could not remove {}", dir.display()))
        }
        _ => Ok(()),
    }
}

/// Where an install gets the model files.
#[derive(Clone, Debug)]
pub enum Source {
    Download,
    /// A folder that already holds the files (offline installs, development).
    Folder(PathBuf),
}

/// A queued model install.
#[derive(Clone, Debug)]
pub struct InstallJob {
    pub spec: &'static ModelSpec,
    pub root: PathBuf,
    pub source: Source,
}

impl InstallJob {
    pub fn run(
        &self,
        id: u64,
        cancel: &AtomicBool,
        report: impl Fn(f32, Option<f32>, &'static str),
    ) -> Result<()> {
        install(
            &self.root,
            self.spec,
            &self.source,
            &super::helper(),
            id,
            cancel,
            report,
        )
    }
}

/// Fetch, verify and publish a model into `root`, replacing a damaged install.
pub fn install(
    root: &Path,
    spec: &ModelSpec,
    source: &Source,
    infer: &Path,
    id: u64,
    cancel: &AtomicBool,
    report: impl Fn(f32, Option<f32>, &'static str),
) -> Result<()> {
    std::fs::create_dir_all(root)
        .with_context(|| format!("Could not create {}", root.display()))?;
    let scratch = Scratch::new(root, id)?;
    let total = spec.download_size().max(1) as f32;
    let mut done = 0u64;
    for file in spec.files {
        let target = scratch.path.join(file.name);
        let base = done;
        let progress = |bytes: u64| {
            let overall = 0.9 * (base + bytes) as f32 / total;
            report(overall, Some(overall / 0.9), "Downloading model");
        };
        match source {
            Source::Download => download(&spec.url(file), &target, cancel, progress)?,
            Source::Folder(from) => {
                if cancel.load(Ordering::Relaxed) {
                    bail!("cancelled");
                }
                progress(0);
                std::fs::copy(from.join(file.name), &target).with_context(|| {
                    format!("Could not copy {}", from.join(file.name).display())
                })?;
            }
        }
        done += file.size;
    }
    std::fs::write(scratch.path.join("manifest.json"), spec.manifest())?;

    report(0.9, Some(0.0), "Verifying model");
    let mut cmd = Command::new(infer);
    cmd.arg("verify").arg(&scratch.path);
    run_helper(cmd, cancel, |line| {
        if let Some((a, b)) = line
            .strip_prefix("progress=")
            .and_then(|p| p.split_once('/'))
            && let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>())
        {
            let f = (a / b.max(1.0)) as f32;
            report(0.9 + 0.1 * f, Some(f), "Verifying model");
        }
    })
    .context("Model verification failed")?;

    let dest = dir(root, spec);
    if dest.exists() {
        remove(root, spec)?;
    }
    std::fs::rename(&scratch.path, &dest)
        .with_context(|| format!("Could not move the model to {}", dest.display()))?;
    scratch.keep();
    log::info(
        "models",
        format!("installed {} in {}", spec.id, dest.display()),
    );
    Ok(())
}

/// Download with the system curl (see `update.rs`), polling the partial file for progress.
fn download(url: &str, to: &Path, cancel: &AtomicBool, progress: impl Fn(u64)) -> Result<()> {
    log::info("models", format!("downloading {url}"));
    let mut cmd = crate::update::curl(4 * 60 * 60);
    cmd.arg("-o")
        .arg(to)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("Could not run curl")?;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("cancelled");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        progress(std::fs::metadata(to).map(|m| m.len()).unwrap_or(0));
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
        }
        bail!("Download of {url} failed: {}", err.trim());
    }
    Ok(())
}

/// Run `weebshot-infer`, feeding its stdout lines to `on_line`; stderr ends up in the error.
pub fn run_helper(
    mut cmd: Command,
    cancel: &AtomicBool,
    mut on_line: impl FnMut(&str),
) -> Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Could not start {}. Use a packaged build with the AI helper installed",
            Path::new(cmd.get_program()).display()
        )
    })?;
    let stderr = child.stderr.take().unwrap();
    let stderr_reader = std::thread::spawn(move || {
        let lines: Vec<String> = BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
            .filter(|l| !l.trim().is_empty())
            .collect();
        for line in &lines {
            log::warn("AI helper", line.clone());
        }
        lines
    });
    let (tx, rx) = crossbeam_channel::unbounded();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            break;
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => on_line(&line),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                if child.try_wait()?.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let status = child.wait()?;
    let stderr = stderr_reader.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    if !status.success() {
        let last = stderr.last().map(String::as_str).unwrap_or("no output");
        bail!("weebshot-infer failed ({status}): {last}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::catalog::BEN3;

    #[test]
    fn status_tracks_files_and_sizes() {
        let root = std::env::temp_dir().join(format!("weebshot-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(status(&root, &BEN3), Status::NotInstalled);
        let dir = dir(&root, &BEN3);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(status(&root, &BEN3), Status::Damaged);
        std::fs::write(dir.join("manifest.json"), BEN3.manifest()).unwrap();
        for file in BEN3.files {
            let f = std::fs::File::create(dir.join(file.name)).unwrap();
            f.set_len(file.size).unwrap(); // sparse
        }
        assert_eq!(status(&root, &BEN3), Status::Installed);
        std::fs::File::create(dir.join(BEN3.files[0].name))
            .unwrap()
            .set_len(1)
            .unwrap();
        assert_eq!(status(&root, &BEN3), Status::Damaged);
        remove(&root, &BEN3).unwrap();
        assert_eq!(status(&root, &BEN3), Status::NotInstalled);
        remove(&root, &BEN3).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn default_root_ends_in_weebshot_models() {
        assert!(default_root().ends_with(Path::new("weebshot").join("models")));
    }
}
