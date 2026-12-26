//! Opening and closing media files: the file dialogs, the output directory and still
//! naming helpers.

use std::path::{Path, PathBuf};

use crate::util::expand_template;

use super::{App, IMAGE_EXTENSIONS, SUBTITLE_EXTENSIONS, VIDEO_EXTENSIONS, clipboard, timeline};

impl App {
    pub(super) fn open(&mut self, path: &Path) {
        self.stop_shuttle();
        self.play_until = None;
        match self.player.load(path) {
            Ok(()) => {
                self.automation.media_revision = self.automation.media_revision.wrapping_add(1);
                self.in_point = None;
                self.out_point = None;
                self.set_looping(false);
                self.cues = None;
                self.preview_subs = None;
                self.thumbs = None;
                self.waveform = None;
                self.timeline = timeline::TimelineState::default();
                // The preview zoom and pan framed the previous video.
                self.reset_view_zoom();
            }
            Err(e) => self.error(format!("{e:#}")),
        }
    }

    pub(super) fn open_dialog(&mut self) {
        let mut dialog = self
            .file_dialog
            .clone()
            .add_filter(
                "Videos and images",
                &[VIDEO_EXTENSIONS, IMAGE_EXTENSIONS].concat(),
            )
            .add_filter("Video", VIDEO_EXTENSIONS)
            .add_filter("Image", IMAGE_EXTENSIONS);
        if let Some(dir) = self.player.file.as_ref().and_then(|f| f.parent()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open(&path);
        }
    }

    pub(super) fn load_subtitle_dialog(&mut self) {
        let mut dialog = self
            .file_dialog
            .clone()
            .add_filter("Subtitle", SUBTITLE_EXTENSIONS);
        if let Some(dir) = self.player.file.as_ref().and_then(|f| f.parent()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file()
            && let Err(e) = self.player.add_sub(&path)
        {
            self.error(format!("{e:#}"));
        }
    }

    pub(super) fn close(&mut self) {
        self.automation.media_revision = self.automation.media_revision.wrapping_add(1);
        self.stop_shuttle();
        self.play_until = None;
        self.player.close();
        self.in_point = None;
        self.out_point = None;
        self.set_looping(false);
        self.cues = None;
        self.preview_subs = None;
        // Background decoders and caches belong to the closed file; drop them now
        // instead of keeping their textures and ffmpeg processes around until the
        // next file is opened.
        self.thumbs = None;
        self.waveform = None;
        self.timeline = timeline::TimelineState::default();
    }

    pub(super) fn out_dir(&self) -> Option<PathBuf> {
        let file = self.player.file.as_ref()?;
        self.settings.out_dir.clone().or_else(|| {
            // A pasted image lives in a temp folder; its results belong somewhere the user
            // will find them.
            if file.starts_with(clipboard::pasted_dir()) {
                Some(crate::util::pictures_dir())
            } else {
                file.parent().map(Path::to_path_buf)
            }
        })
    }

    /// A still image is open instead of a video: no timeline, no playback.
    pub(super) fn is_image(&self) -> bool {
        self.player.file.is_some() && self.player.image
    }

    /// File name (without extension) for a still of the current frame. An image has no
    /// position to put in the name, so it's just the image's own name.
    pub(super) fn still_base(&self) -> String {
        if self.is_image() {
            self.stem()
        } else {
            expand_template(&self.settings.shot_template, &self.template_vars(&[]))
        }
    }

    pub(super) fn stem(&self) -> String {
        self.player
            .file
            .as_ref()
            .and_then(|f| f.file_stem())
            .map_or_else(|| "clip".into(), |s| s.to_string_lossy().into_owned())
    }
}
