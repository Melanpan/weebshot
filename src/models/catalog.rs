//! The optional AI models weebshot knows how to download and run.
//!
//! Adding a model that does an existing [`Task`] is one entry in [`CATALOG`]; a new kind of task
//! also needs a `Task` variant here, its support in `weebshot-infer`, and its options in the AI tab.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    /// Cut the subject out: an alpha mask from an RGB image.
    Matte,
}

impl Task {
    pub fn label(self) -> &'static str {
        match self {
            Self::Matte => "Background removal",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ModelFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ModelSpec {
    /// Folder name in the model store, and the id MCP clients pass.
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    pub task: Task,
    pub license: &'static str,
    pub homepage: &'static str,
    /// The `.onnx` graph; its external data files are listed in `files` too.
    pub model: &'static str,
    pub input_name: &'static str,
    /// Square input edge in pixels.
    pub input_size: u32,
    pub output_name: &'static str,
    pub files: &'static [ModelFile],
}

pub const BEN3: ModelSpec = ModelSpec {
    id: "ben3",
    name: "BEN3",
    summary: "Background Erase Network by Prama LLC. Cuts the subject out of a frame.",
    task: Task::Matte,
    license: "DINOv3 License (weights; BEN3 code is MIT)",
    homepage: "https://huggingface.co/PramaLLC/BEN3",
    // The weights are a derivative of Meta DINOv3 (1.b.i): redistributed copies must carry the
    // DINOv3 License, which the `models` release hosts as LICENSE-DINOv3.md.
    model: "ben3.onnx",
    input_name: "image",
    input_size: 1024,
    output_name: "alpha",
    files: &[
        ModelFile {
            name: "ben3.onnx",
            size: 1_658_468,
            sha256: "0f99305cf903941c7c94428e8707664bc6601a0861aac8927156ecf089126472",
        },
        ModelFile {
            name: "ben3.onnx.data",
            size: 431_797_504,
            sha256: "9fccbb145398fd386470c923dfaf3e57e92570b8eee0ccd485c3229a6e9195fb",
        },
    ],
};

pub const CATALOG: &[&ModelSpec] = &[&BEN3];

/// Model files are release assets of the `models` tag: `<base>/<file>`, so file names must be
/// unique across the catalog. That release is a pre-release, so the update check's
/// `releases/latest` never returns it; it also carries NOTICE.md and each model's license.
fn default_base() -> String {
    format!(
        "{}/releases/download/models",
        env!("CARGO_PKG_REPOSITORY").trim_end_matches('/')
    )
}

pub fn get(id: &str) -> Option<&'static ModelSpec> {
    CATALOG.iter().copied().find(|m| m.id == id)
}

/// `WEEBSHOT_MODELS_URL` overrides the download location (mirrors, local testing).
pub fn download_base() -> String {
    std::env::var("WEEBSHOT_MODELS_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_base)
        .trim_end_matches('/')
        .to_string()
}

impl ModelSpec {
    pub fn download_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn url(&self, file: &ModelFile) -> String {
        format!("{}/{}", download_base(), file.name)
    }

    /// The `manifest.json` `weebshot-infer` reads next to the installed files.
    pub fn manifest(&self) -> String {
        serde_json::to_string_pretty(&serde_json::json!({
            "id": self.id,
            "task": self.task,
            "model": self.model,
            "input": { "name": self.input_name, "size": self.input_size },
            "output": { "name": self.output_name },
            "files": self.files,
        }))
        .expect("manifest serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_entries_are_consistent() {
        for spec in CATALOG {
            assert!(
                spec.files.iter().any(|f| f.name == spec.model),
                "{}",
                spec.id
            );
            for file in spec.files {
                assert_eq!(file.sha256.len(), 64);
                assert!(file.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
                assert!(!file.name.contains(['/', '\\']));
            }
            assert_eq!(get(spec.id).map(|s| s.id), Some(spec.id));
            let others = CATALOG.iter().filter(|o| o.id != spec.id);
            for other in others {
                for file in spec.files {
                    assert!(other.files.iter().all(|f| f.name != file.name));
                }
            }
            let manifest: serde_json::Value = serde_json::from_str(&spec.manifest()).unwrap();
            assert_eq!(manifest["task"], "matte");
            assert_eq!(manifest["input"]["size"], spec.input_size);
            assert_eq!(manifest["files"][0]["name"], spec.files[0].name);
        }
    }
}
