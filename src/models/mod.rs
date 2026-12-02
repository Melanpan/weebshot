//! Optional AI models: what exists ([`catalog`]), what is installed ([`store`]), and the
//! `weebshot-infer` helper that runs them out of process.

pub mod catalog;
pub mod store;

pub use catalog::{CATALOG, ModelSpec, Task};

/// The `weebshot-infer` helper: next to our exe, a source-tree build, or PATH.
pub fn helper() -> std::path::PathBuf {
    crate::export::find_tool("weebshot-infer")
}
