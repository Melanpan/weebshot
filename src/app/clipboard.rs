use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use eframe::egui;
use image::RgbaImage;

use super::{App, JobState};
use crate::{
    export::{self, SubMode, ffmpeg::StillJob},
    log,
    settings::ShotFormat,
};

#[derive(Default)]
pub(super) struct State {
    backend: Option<arboard::Clipboard>,
    image: Option<crossbeam_channel::Receiver<Result<RgbaImage, String>>>,
    clips: Vec<(u64, PathBuf)>,
    completed_clips: Vec<PathBuf>,
}

impl State {
    fn backend(&mut self) -> Result<&mut arboard::Clipboard, arboard::Error> {
        if self.backend.is_none() {
            self.backend = Some(arboard::Clipboard::new()?);
        }
        Ok(self.backend.as_mut().unwrap())
    }

    pub(super) fn queue_clips(&mut self, clips: Vec<(u64, PathBuf)>) {
        self.clips = clips;
        self.completed_clips.clear();
    }

    pub(super) fn clip_finished(&mut self, id: u64, success: bool) {
        let Some(index) = self.clips.iter().position(|(job, _)| *job == id) else {
            return;
        };
        if success {
            self.completed_clips.push(self.clips.remove(index).1);
        } else {
            self.clips.clear();
            self.completed_clips.clear();
        }
    }
}

struct ScratchShot(PathBuf);

impl Drop for ScratchShot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("frame.png"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(super) fn read_image(path: &Path) -> Result<RgbaImage, String> {
    image::open(path)
        .map(|image| image.into_rgba8())
        .map_err(|error| error.to_string())
}

/// Where pasted pictures are saved so they can be opened like any other file.
pub(super) fn pasted_dir() -> PathBuf {
    std::env::temp_dir().join("weebshot-pasted")
}

/// A copied file (a path, or a `file://` URI from a file manager) as a local path.
fn pasted_path(text: &str) -> Option<PathBuf> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_matches('"');
    let path = match line.strip_prefix("file://") {
        // `file:///home/…`, or `file://localhost/…`; Windows URIs look like `file:///C:/…`.
        Some(rest) => {
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            let decoded = percent_decode(rest)?;
            if cfg!(windows) {
                PathBuf::from(decoded.trim_start_matches('/'))
            } else {
                PathBuf::from(decoded)
            }
        }
        None => PathBuf::from(line),
    };
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let known = super::VIDEO_EXTENSIONS
        .iter()
        .chain(super::IMAGE_EXTENSIONS)
        .any(|e| *e == ext);
    (known && path.is_file()).then_some(path)
}

fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

impl App {
    /// Ctrl+V on the editor (not in a text field): open the pasted picture, or the video or
    /// image whose file was copied.
    ///
    /// egui turns Ctrl+V into a paste event with the clipboard's text, or its image only when
    /// there's no text. On Wayland the text lookup can come back empty for a picture, and then
    /// no event arrives at all; the key's release still does, so read the clipboard ourselves.
    pub(super) fn handle_paste(&mut self, ctx: &egui::Context) {
        let (pasted, released) = ctx.input(|i| {
            let pasted = i.events.iter().rev().find_map(|event| match event {
                egui::Event::PasteImage(image) => Some(Err(image.clone())),
                egui::Event::Paste(text) => Some(Ok(text.clone())),
                _ => None,
            });
            let released = i.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::V,
                        pressed: false,
                        modifiers,
                        ..
                    } if modifiers.command
                )
            });
            (pasted, released)
        });
        let got_event = pasted.is_some();
        match pasted {
            Some(Err(image)) => {
                let rgba = image
                    .pixels
                    .iter()
                    .flat_map(|p| p.to_srgba_unmultiplied())
                    .collect();
                self.open_pasted_image(image.size[0] as u32, image.size[1] as u32, rgba);
            }
            // Text that isn't a file: a picture may still be offered next to it (browsers put
            // a link or HTML beside a copied image).
            Some(Ok(text)) => match pasted_path(&text) {
                Some(path) => self.open(&path),
                None => self.paste_clipboard(false),
            },
            None => {}
        }
        if got_event {
            self.ui.paste_handled = true;
        }
        if released && !std::mem::take(&mut self.ui.paste_handled) && !got_event {
            self.paste_clipboard(false);
        }
    }

    /// File → Paste: the clipboard's picture, or the file copied in a file manager.
    pub(super) fn paste(&mut self) {
        self.paste_clipboard(true);
    }

    /// Open what's on the clipboard. `report_empty`: say so when there's nothing usable.
    fn paste_clipboard(&mut self, report_empty: bool) {
        let clipboard = match self.clipboard.backend() {
            Ok(clipboard) => clipboard,
            Err(error) => return self.error(format!("Could not read the clipboard: {error}")),
        };
        if let Ok(files) = clipboard.get().file_list()
            && let Some(path) = files.iter().find_map(|f| pasted_path(&f.to_string_lossy()))
        {
            return self.open(&path);
        }
        if let Ok(image) = clipboard.get_image() {
            let (width, height) = (image.width as u32, image.height as u32);
            return self.open_pasted_image(width, height, image.bytes.into_owned());
        }
        if let Ok(text) = clipboard.get_text()
            && let Some(path) = pasted_path(&text)
        {
            return self.open(&path);
        }
        if report_empty {
            self.error("The clipboard has no picture or video file");
        }
    }

    fn open_pasted_image(&mut self, width: u32, height: u32, rgba: Vec<u8>) {
        let Some(image) = RgbaImage::from_raw(width, height, rgba) else {
            return self.error("The pasted picture is malformed");
        };
        let dir = pasted_dir();
        let saved = std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                let path = crate::util::unique_path(&dir, "pasted", "png");
                // Screenshots are opaque: keep them RGB, which is smaller and shows as a plain
                // picture rather than an image with (unused) transparency.
                let saved = if image.pixels().all(|p| p[3] == 255) {
                    image::DynamicImage::ImageRgba8(image)
                        .into_rgb8()
                        .save(&path)
                } else {
                    image.save(&path)
                };
                saved.map(|()| path).map_err(|e| e.to_string())
            });
        match saved {
            Ok(path) => {
                log::info("app", format!("pasted {width}×{height} image"));
                self.open(&path);
            }
            Err(error) => self.error(format!("Could not keep the pasted picture: {error}")),
        }
    }

    fn image_copy_pending(&self) -> bool {
        self.clipboard.image.is_some()
            || self.jobs.iter().any(|job| {
                job.output.is_none()
                    && matches!(job.state, JobState::Queued | JobState::Running { .. })
            })
    }

    pub(super) fn set_clipboard_image(&mut self, image: RgbaImage) -> Result<(), arboard::Error> {
        let (width, height) = image.dimensions();
        self.clipboard.backend()?.set_image(arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(image.into_raw()),
        })
    }

    pub(super) fn load_clipboard_image(
        &mut self,
        ctx: &egui::Context,
        load: impl FnOnce() -> Result<RgbaImage, String> + Send + 'static,
    ) {
        if self.image_copy_pending() {
            return self.error("Wait for the current image copy to finish");
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load());
            ctx.request_repaint();
        });
        self.clipboard.image = Some(rx);
    }

    pub(super) fn copy_screenshot(&mut self, ctx: &egui::Context) {
        if self.image_copy_pending() {
            return self.error("Wait for the current image copy to finish");
        }
        // An image clipboard holds one still. Both uses the burned-in variant.
        let burn = self.effective_sub_mode(self.settings.shot_subs) != SubMode::Off;
        if self.settings.shot_anime4k.enabled {
            return match self.queue_upscaled_frame(burn, None) {
                Ok(()) => self.info("Anime4K frame copy queued"),
                Err(error) => self.error(error),
            };
        }
        let Some(input) = self.player.file.clone() else {
            return self.error("Open a video first");
        };
        let id = self.next_job_id;
        self.next_job_id += 1;
        let dir = std::env::temp_dir().join(format!("weebshot-copy-{}-{id}", std::process::id()));
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        if let Err(error) = builder.create(&dir) {
            return self.error(format!("Could not prepare screenshot: {error}"));
        }
        let scratch = ScratchShot(dir);
        let path = scratch.0.join("frame.png");
        if self.settings.shot_crop
            && let Some(crop) = self.view_crop()
        {
            if self.tool_status.ffmpeg.is_err() {
                return self.error("Cropped screenshots need ffmpeg");
            }
            let subs = if burn {
                match self.sub_source() {
                    Ok(source) => source,
                    Err(error) => return self.error(error),
                }
            } else {
                None
            };
            let job = StillJob {
                input,
                time: self.player.time,
                fps: self.player.fps,
                crop: Some(crop),
                subs,
                output: path,
            };
            let ffmpeg = self.tools.ffmpeg.clone();
            self.load_clipboard_image(ctx, move || {
                let _scratch = scratch;
                export::run_still(&ffmpeg, &job)?;
                read_image(&job.output)
            });
        } else {
            if let Err(error) = self.player.screenshot(&path, ShotFormat::Png, burn) {
                return self.error(format!("{error:#}"));
            }
            self.load_clipboard_image(ctx, move || {
                let _scratch = scratch;
                read_image(&path)
            });
        }
    }

    pub(super) fn poll_clipboard(&mut self) {
        if let Some(result) = self
            .clipboard
            .image
            .as_ref()
            .and_then(|rx| match rx.try_recv() {
                Ok(result) => Some(result),
                Err(crossbeam_channel::TryRecvError::Empty) => None,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    Some(Err("Image copy worker stopped".into()))
                }
            })
        {
            self.clipboard.image = None;
            let result = result.and_then(|image| {
                self.set_clipboard_image(image)
                    .map_err(|error| error.to_string())
            });
            match result {
                Ok(()) => self.info("Copied image to clipboard"),
                Err(error) => self.error(format!("Could not copy image: {error}")),
            }
        }
        if self.clipboard.clips.is_empty() && !self.clipboard.completed_clips.is_empty() {
            let paths = std::mem::take(&mut self.clipboard.completed_clips);
            match self
                .clipboard
                .backend()
                .and_then(|clipboard| clipboard.set().file_list(&paths))
            {
                Ok(()) => self.info("Copied exported clips to clipboard"),
                Err(error) => self.error(format!(
                    "Clips saved, but could not copy to clipboard: {error}"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_text_opens_only_existing_media_files() {
        let dir = std::env::temp_dir().join(format!("weebshot-paste-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.png");
        std::fs::write(&file, b"x").unwrap();
        let shown = file.to_str().unwrap();
        assert_eq!(pasted_path(shown), Some(file.clone()));
        assert_eq!(pasted_path(&format!("\"{shown}\"\n")), Some(file.clone()));
        if !cfg!(windows) {
            let uri = format!("file://{}", shown.replace(' ', "%20"));
            assert_eq!(pasted_path(&uri), Some(file.clone()));
        }
        assert_eq!(pasted_path("just some text"), None);
        assert_eq!(
            pasted_path(&dir.join("missing.png").to_string_lossy()),
            None
        );
        let notes = dir.join("notes.txt");
        std::fs::write(&notes, b"x").unwrap();
        assert_eq!(pasted_path(&notes.to_string_lossy()), None);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(percent_decode("%E2%9C%93%2"), None);
        assert_eq!(percent_decode("%E2%9C%93").as_deref(), Some("✓"));
    }

    #[test]
    fn waits_for_every_requested_clip_and_ignores_unrelated_jobs() {
        let mut clipboard = State::default();
        let raw = PathBuf::from("raw.mp4");
        let subbed = PathBuf::from("subbed.mp4");
        clipboard.queue_clips(vec![(1, subbed.clone()), (2, raw.clone())]);
        clipboard.clip_finished(3, false);
        clipboard.clip_finished(1, true);
        assert_eq!(clipboard.clips.len(), 1);
        clipboard.clip_finished(2, true);
        assert!(clipboard.clips.is_empty());
        assert_eq!(clipboard.completed_clips, [subbed, raw]);
    }

    #[test]
    fn cancelled_variant_clears_pending_clipboard_copy() {
        let mut clipboard = State::default();
        clipboard.queue_clips(vec![(1, "subbed.mp4".into()), (2, "raw.mp4".into())]);
        clipboard.clip_finished(1, true);
        clipboard.clip_finished(2, false);
        assert!(clipboard.clips.is_empty());
        assert!(clipboard.completed_clips.is_empty());
    }
}
