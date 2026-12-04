//! `stitch_find_scenes`: a whole-video search for stitchable camera pans as an
//! automation job. It writes no output; `jobs_get` reports the scenes as they
//! are found, and a preview shows their panoramas on one contact sheet.
use crate::export::Scratch;
use crate::stitch::scan::{self, Check, Event, ScanJob, Scene};
use anyhow::Result;
use crossbeam_channel::{Receiver, unbounded};
use image::RgbImage;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Searches log their temporary stitches under a job id. Keep them apart from
/// the GUI's own stitch ids, which share the process and its temp folder.
const ID_SPACE: u64 = 1 << 48;

enum Message {
    Event(Event),
    Done(Result<usize, String>),
}

pub(super) struct Search {
    rx: Receiver<Message>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    scenes: Vec<Scene>,
    /// Holds the contact sheet `jobs_get` previews; removed with the job.
    scratch: Scratch,
    sheet: PathBuf,
    /// Scenes changed since the sheet was drawn.
    dirty: bool,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Search {
    /// Still searching (the thread has not reported its end).
    pub(super) fn running(&self) -> bool {
        self.thread.is_some()
    }

    pub(super) fn start(
        ffmpeg: PathBuf,
        id: u64,
        job: ScanJob,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self> {
        let scratch = Scratch::new(&std::env::temp_dir(), id)?;
        let sheet = scratch.path.join("scenes.jpg");
        let (tx, rx) = unbounded();
        let thread = {
            let cancel = cancel.clone();
            std::thread::Builder::new()
                .name("mcp-scene-scan".into())
                .spawn(move || {
                    let result = scan::scan(&ffmpeg, ID_SPACE + id, &job, &cancel, |event| {
                        let _ = tx.send(Message::Event(event));
                    });
                    let _ = tx.send(Message::Done(result.map_err(|e| format!("{e:#}"))));
                })?
        };
        Ok(Self {
            rx,
            cancel,
            thread: Some(thread),
            scenes: Vec::new(),
            scratch,
            sheet,
            dirty: false,
        })
    }

    /// Apply what the search reported to the job's state. Returns the final
    /// result once the search has ended.
    pub(super) fn update(&mut self, state: &mut Value) -> Option<Result<(), String>> {
        let mut done = None;
        for message in self.rx.try_iter() {
            match message {
                Message::Event(Event::Progress(progress, stage)) => {
                    state["status"] = json!("running");
                    state["progress"] = json!(progress);
                    state["stage"] = json!(stage);
                }
                Message::Event(Event::Found(scene)) => {
                    self.scenes.push(scene);
                    self.dirty = true;
                }
                Message::Event(Event::Checked {
                    index,
                    check,
                    preview,
                }) => {
                    if let Some(scene) = self.scenes.get_mut(index) {
                        scene.check = check;
                        if let Some(preview) = preview {
                            scene.preview = preview;
                        }
                        self.dirty = true;
                    }
                }
                Message::Done(result) => {
                    if let Some(thread) = self.thread.take() {
                        let _ = thread.join();
                    }
                    done = Some(result.map(|_| ()));
                    break;
                }
            }
        }
        if done.is_some() {
            // A cancelled thorough search never stitched the rest.
            for scene in &mut self.scenes {
                if scene.check == Check::Pending {
                    scene.check = Check::Unchecked;
                    self.dirty = true;
                }
            }
        }
        if self.dirty {
            self.dirty = false;
            state["scenes"] = json!(
                self.scenes
                    .iter()
                    .enumerate()
                    .map(describe)
                    .collect::<Vec<_>>()
            );
            state["scene_count"] = json!(self.scenes.len());
            state["stitched_count"] = json!(
                self.scenes
                    .iter()
                    .filter(|s| matches!(s.check, Check::Passed { .. }))
                    .count()
            );
            match self.draw() {
                Ok(()) => state["scene_sheet"] = json!(self.sheet),
                Err(e) => crate::log::error("mcp", format!("scene sheet: {e:#}")),
            }
        }
        done
    }

    fn draw(&self) -> Result<()> {
        let tiles: Vec<(RgbImage, f64)> = self
            .scenes
            .iter()
            .filter(|s| !matches!(s.check, Check::Failed(_)))
            .map(|s| {
                (
                    image::DynamicImage::ImageRgba8(s.preview.clone()).to_rgb8(),
                    s.start,
                )
            })
            .collect();
        if tiles.is_empty() {
            return Ok(());
        }
        let sheet = super::inspection::scene_sheet(&tiles)?;
        // Replace atomically: a preview may be reading the previous sheet.
        // JPEG keeps a sheet of four dozen panoramas to a few hundred kB.
        let staged = self.scratch.path.join("scenes.tmp.jpg");
        let mut file = std::io::BufWriter::new(std::fs::File::create(&staged)?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 85).encode_image(&sheet)?;
        drop(file);
        std::fs::rename(&staged, &self.sheet)?;
        Ok(())
    }
}

fn describe((index, scene): (usize, &Scene)) -> Value {
    let mut value = json!({
        "index": index,
        "start_seconds": scene.start,
        "end_seconds": scene.end,
        "direction": scene.direction,
        "size_frames": 1.0 + scene.travel,
    });
    match &scene.check {
        Check::Unchecked => value["check"] = json!("unchecked"),
        Check::Pending => value["check"] = json!("pending"),
        Check::Passed {
            confidence,
            dimensions,
            frames,
        } => {
            value["check"] = json!("stitched");
            value["stitch"] = json!({
                "dimensions": [dimensions.0, dimensions.1],
                "frames": frames,
                "confidence": confidence,
            });
        }
        Check::Failed(reason) => {
            value["check"] = json!("failed");
            value["error"] = json!(reason);
        }
    }
    value
}
