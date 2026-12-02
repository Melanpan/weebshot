//! Optional AI models: what exists ([`catalog`]), what is installed ([`store`]), and the
//! `weebshot-infer` helper that runs them out of process.

pub mod catalog;
pub mod store;

pub use catalog::{CATALOG, ModelSpec, Task};

/// The catalog with each model's install status in `root`, for automation clients.
pub fn list_json(root: &std::path::Path) -> serde_json::Value {
    let models: Vec<_> = CATALOG
        .iter()
        .map(|spec| {
            let status = match store::status(root, spec) {
                store::Status::Installed => "installed",
                store::Status::NotInstalled => "not_installed",
                store::Status::Damaged => "damaged",
            };
            serde_json::json!({
                "id": spec.id,
                "name": spec.name,
                "task": spec.task,
                "summary": spec.summary,
                "license": spec.license,
                "homepage": spec.homepage,
                "download_bytes": spec.download_size(),
                "status": status,
            })
        })
        .collect();
    serde_json::json!({ "models": models, "models_directory": root })
}

/// The `weebshot-infer` helper: next to our exe, a source-tree build, or PATH.
pub fn helper() -> std::path::PathBuf {
    crate::export::find_tool("weebshot-infer")
}
