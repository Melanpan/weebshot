//! `manifest.json`, written by weebshot next to an installed model's files.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub task: Task,
    /// The `.onnx` graph to load. Its external data files sit next to it.
    pub model: String,
    pub input: Io,
    pub output: Io,
    pub files: Vec<File>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    /// RGB `[B,3,S,S]` in [0,1] (stretched with cv2-style Lanczos4) → alpha `[B,1,S,S]` in [0,1].
    Matte,
}

#[derive(Debug, Deserialize)]
pub struct Io {
    pub name: String,
    /// Square input edge in pixels; unused for outputs.
    #[serde(default)]
    pub size: u32,
}

#[derive(Debug, Deserialize)]
pub struct File {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("manifest.json");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let manifest: Self =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if manifest.input.size == 0 {
            bail!("{}: input.size must be set", path.display());
        }
        if !manifest.files.iter().any(|f| f.name == manifest.model) {
            bail!(
                "{}: model {} is not in files",
                path.display(),
                manifest.model
            );
        }
        for file in &manifest.files {
            if file.name.contains(['/', '\\']) || file.name.starts_with('.') {
                bail!("{}: bad file name {:?}", path.display(), file.name);
            }
        }
        Ok(manifest)
    }

    pub fn model_path(&self, dir: &Path) -> PathBuf {
        dir.join(&self.model)
    }

    /// Check every file's size and SHA-256. `progress` gets the bytes hashed so far and the total.
    pub fn verify(&self, dir: &Path, mut progress: impl FnMut(u64, u64)) -> Result<()> {
        let total: u64 = self.files.iter().map(|f| f.size).sum();
        let mut done = 0u64;
        for file in &self.files {
            let path = dir.join(&file.name);
            let len = std::fs::metadata(&path)
                .with_context(|| format!("{} is missing", file.name))?
                .len();
            if len != file.size {
                bail!("{} is {len} bytes, expected {}", file.name, file.size);
            }
            let mut reader = std::fs::File::open(&path)?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                done += n as u64;
                progress(done, total);
            }
            let digest: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if !digest.eq_ignore_ascii_case(&file.sha256) {
                bail!("{} is corrupt (SHA-256 mismatch)", file.name);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_checks_size_and_hash() {
        let dir = std::env::temp_dir().join(format!("weebshot-infer-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.onnx"), b"abc").unwrap();
        let json = |sha: &str, size: u64| {
            format!(
                r#"{{"id":"t","task":"matte","model":"m.onnx","input":{{"name":"image","size":8}},
                "output":{{"name":"alpha"}},"files":[{{"name":"m.onnx","size":{size},"sha256":"{sha}"}}]}}"#
            )
        };
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        std::fs::write(dir.join("manifest.json"), json(good, 3)).unwrap();
        Manifest::load(&dir)
            .unwrap()
            .verify(&dir, |_, _| {})
            .unwrap();
        std::fs::write(dir.join("manifest.json"), json(good, 4)).unwrap();
        assert!(
            Manifest::load(&dir)
                .unwrap()
                .verify(&dir, |_, _| {})
                .is_err()
        );
        std::fs::write(dir.join("manifest.json"), json(&"0".repeat(64), 3)).unwrap();
        assert!(
            Manifest::load(&dir)
                .unwrap()
                .verify(&dir, |_, _| {})
                .is_err()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
