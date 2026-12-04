//! The main window: state, actions and top-level layout.

mod ai;
mod automation;
mod clipboard;
mod dock;
mod docs;
mod menu;
mod options;
mod scenes;
mod settings_ui;
pub mod shots;
mod sidebar;
mod stitching;
mod timeline;
mod updates;
mod viewer;
mod widgets;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use crate::export::ffmpeg::StillJob;
use crate::export::{
    self, ClipFormat, ClipJob, Crop, ExportJob, JobEvent, Runner, SubMode, SubSource, Tools,
};
use crate::fonts::icon;
use crate::keymap::Action;
use crate::log;
use crate::player::Player;
use crate::settings::{Settings, SideTab, Step, StepUnit};
use crate::sounds::{Sound, Sounds};
use crate::subs::{CueLoader, CueSource, PreviewSubs};
use crate::theme::Palette;
use crate::thumbs::Thumbs;
use crate::tracks::{TrackKind, relative_sub_index};
use crate::util::{expand_template, fmt_time, frame_at, time_tag, unique_path_avoiding};
use crate::waveform::Waveform;

pub use shots::Script;

/// Shared Wayland application identity for the main window and every child window.
pub const APP_ID: &str = "weebshot";

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "webm", "avi", "mov", "m2ts", "ts", "wmv", "flv", "m4v",
];

/// Still images weebshot opens like a video: one picture, no timeline. Animated GIF/APNG/WebP
/// open as videos (mpv decides once the file is loaded; see `Player::image`).
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "avif", "bmp", "tif", "tiff"];

pub const SUBTITLE_EXTENSIONS: &[&str] = &["ass", "ssa", "srt", "vtt", "sub"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum OptionsPage {
    General,
    Playback,
    Export,
    Appearance,
    Shortcuts,
    Ai,
    Advanced,
}

pub enum JobState {
    Queued,
    Running {
        stage: &'static str,
        /// Progress of the current step, `None` if it can't be measured.
        step: Option<f32>,
    },
    Done,
    Failed(String),
}

pub struct JobView {
    id: u64,
    name: String,
    output: Option<PathBuf>,
    details: Option<String>,
    retry: Option<ExportJob>,
    progress: f32,
    state: JobState,
    cancel: Arc<AtomicBool>,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    /// Output file size, read once when the job finished.
    size: Option<u64>,
    /// What the Queue says when a job without an output file finishes.
    done: &'static str,
}

#[derive(Default)]
struct LogView {
    min_level: Option<log::Level>,
    search: String,
    follow: bool,
    /// Filtered lines, rebuilt only when the log or the filter changes
    /// (`cache_key`: log sequence, lowercased search, level).
    cache: Vec<log::Line>,
    cache_key: Option<(usize, String, Option<log::Level>)>,
}

/// A GPU encoder and whether its test encode worked.
type HwProbe = (export::HwEncoder, Result<(), String>);

/// Window/dialog state that isn't persisted.
struct UiState {
    show_options: bool,
    options_page: OptionsPage,
    settings_ui: settings_ui::State,
    show_docs: bool,
    docs_page: usize,
    docs_cache: egui_commonmark::CommonMarkCache,
    show_about: bool,
    show_update: bool,
    /// Action waiting for a key press in Options → Shortcuts.
    capturing: Option<Action>,
    capture_mode: sidebar::CaptureMode,
    /// egui delivered this Ctrl+V's clipboard contents when the key went down.
    paste_handled: bool,
    /// Where the side panel was drawn last frame (for cropping docs screenshots).
    side_rect: egui::Rect,
    /// Running GPU encoder detection, and its last results.
    hw_probe: Option<crossbeam_channel::Receiver<Vec<HwProbe>>>,
    hw_results: Vec<HwProbe>,
    /// Force the GIF optimization section open (docs screenshots).
    gif_section_open: Option<bool>,
    log_view: LogView,
    /// Text being typed into the timecode field.
    timecode_edit: Option<String>,
}

pub struct ToolStatus {
    ffmpeg: Result<String, String>,
    gifsicle: Option<String>,
}

pub struct App {
    automation: automation::State,
    ai: ai::State,
    player: Player,
    /// Parent handles stay valid for the lifetime of the main window / App.
    file_dialog: rfd::FileDialog,
    settings: Settings,
    palette: Palette,
    tools: Tools,
    tool_status: ToolStatus,
    tool_probe: Option<crossbeam_channel::Receiver<(Tools, ToolStatus)>>,
    runner: Runner,
    jobs: Vec<JobView>,
    next_job_id: u64,
    in_point: Option<f64>,
    out_point: Option<f64>,
    looping: bool,
    timeline: timeline::TimelineState,
    cues: Option<CueLoader>,
    preview_subs: Option<PreviewSubs>,
    thumbs: Option<Thumbs>,
    waveform: Option<Waveform>,
    shuttle_ui: widgets::ShuttleState,
    /// Current shuttle speed (negative = backwards, 0 = off).
    shuttle: f64,
    /// Virtual playhead while shuttling backwards (done with seeks).
    reverse_pos: f64,
    /// Playing a single subtitle line: stop at this time (set at the given instant).
    play_until: Option<(f64, Instant)>,
    /// Automated run that captures the documentation screenshots.
    script: Option<shots::Script>,
    /// Where the timeline was drawn last frame (for cropping docs screenshots).
    timeline_rect: egui::Rect,
    ui: UiState,
    sounds: Sounds,
    stitch: stitching::State,
    scenes: scenes::State,
    clipboard: clipboard::State,
    /// Background still-image save.
    shot_rx: Option<crossbeam_channel::Receiver<Result<Vec<String>, String>>>,
    /// Title last sent to the window, so it's only updated on change.
    window_title: String,
    updater: crate::update::Updater,
    view: viewer::ViewState,
    /// Actions requested by menus/buttons this frame, run after drawing.
    pending: Vec<Action>,
    message: Option<(String, bool, Instant)>,
}

fn tool_paths(settings: &Settings) -> Tools {
    let ffmpeg = settings
        .ffmpeg_path
        .clone()
        .unwrap_or_else(|| export::find_tool("ffmpeg"));
    let gifsicle = settings
        .gifsicle_path
        .clone()
        .unwrap_or_else(|| export::find_tool("gifsicle"));
    Tools {
        ffmpeg,
        gifsicle: Some(gifsicle),
    }
}

fn detect_tools(mut tools: Tools) -> (Tools, ToolStatus) {
    let ffmpeg = &tools.ffmpeg;
    let gifsicle = tools.gifsicle.as_ref().expect("unprobed gifsicle path");
    let ffmpeg_status = export::tool_version(ffmpeg, "-version").map_err(|e| format!("{e:#}"));
    let gifsicle_status = export::tool_version(gifsicle, "--version").ok();
    match &ffmpeg_status {
        Ok(v) => log::info("app", format!("using {} ({v})", ffmpeg.display())),
        Err(e) => log::error("app", format!("ffmpeg unavailable: {e}")),
    }
    match &gifsicle_status {
        Some(v) => log::info("app", format!("using {} ({v})", gifsicle.display())),
        None => log::info("app", "gifsicle not found; GIF post-optimization disabled"),
    }
    if gifsicle_status.is_none() {
        tools.gifsicle = None;
    }
    (
        tools,
        ToolStatus {
            ffmpeg: ffmpeg_status,
            gifsicle: gifsicle_status,
        },
    )
}

fn spawn_tool_probe(
    tools: Tools,
    ctx: egui::Context,
) -> crossbeam_channel::Receiver<(Tools, ToolStatus)> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send(detect_tools(tools));
        ctx.request_repaint();
    });
    rx
}

fn checking_tools() -> ToolStatus {
    ToolStatus {
        ffmpeg: Err("Checking external tools…".into()),
        gifsicle: None,
    }
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_file: Option<PathBuf>,
        script: Option<shots::Script>,
    ) -> anyhow::Result<Self> {
        // The screenshot run uses default settings and never saves them.
        let mut settings: Settings = if script.is_some() {
            Settings::default()
        } else {
            cc.storage
                .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
                .unwrap_or_default()
        };
        settings.keymap.migrate();

        crate::fonts::install(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        // The screenshot run draws Options/Help inside the main window so one capture
        // shows them (separate native windows can't be captured from here).
        if script.is_some() {
            cc.egui_ctx.set_embed_viewports(true);
        }
        egui_extras::install_image_loaders(&cc.egui_ctx);
        docs::register_images(&cc.egui_ctx);
        settings.theme.apply(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(settings.ui_scale);

        let player = Player::new(cc, &settings)?;
        player.set_volume(settings.volume);
        player.set_sub_visibility(settings.show_subs_preview);

        let tools = tool_paths(&settings);
        let tool_probe = Some(spawn_tool_probe(tools.clone(), cc.egui_ctx.clone()));
        let tool_status = checking_tools();
        let runner = Runner::new(tools.clone(), cc.egui_ctx.clone());

        let mut app = Self {
            automation: Default::default(),
            ai: Default::default(),
            file_dialog: rfd::FileDialog::new().set_parent(cc),
            palette: settings.theme.palette(),
            player,
            settings,
            tools,
            tool_status,
            tool_probe,
            runner,
            jobs: Vec::new(),
            next_job_id: 1,
            in_point: None,
            out_point: None,
            looping: false,
            timeline: timeline::TimelineState::default(),
            cues: None,
            preview_subs: None,
            thumbs: None,
            waveform: None,
            shuttle_ui: Default::default(),
            shuttle: 0.0,
            reverse_pos: 0.0,
            play_until: None,
            script,
            timeline_rect: egui::Rect::NOTHING,
            ui: UiState {
                show_options: false,
                options_page: OptionsPage::General,
                settings_ui: settings_ui::State::default(),
                show_docs: false,
                docs_page: 0,
                docs_cache: Default::default(),
                show_about: false,
                show_update: false,
                capturing: None,
                capture_mode: Default::default(),
                paste_handled: false,
                side_rect: egui::Rect::NOTHING,
                gif_section_open: None,
                hw_probe: None,
                hw_results: Vec::new(),
                log_view: LogView {
                    min_level: if cfg!(debug_assertions) {
                        None
                    } else {
                        Some(log::Level::Info)
                    },
                    follow: true,
                    ..Default::default()
                },
                timecode_edit: None,
            },
            sounds: Sounds::new(),
            stitch: Default::default(),
            scenes: Default::default(),
            clipboard: Default::default(),
            shot_rx: None,
            window_title: String::new(),
            updater: crate::update::Updater::new(),
            view: Default::default(),
            pending: Vec::new(),
            message: None,
        };
        if let Some(path) = initial_file {
            app.open(&path);
        }
        app.maybe_check_for_updates(&cc.egui_ctx);
        Ok(app)
    }

    // ---- messages -------------------------------------------------------

    fn info(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        log::info("app", msg.clone());
        self.message = Some((msg, false, Instant::now()));
    }

    fn error(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        log::error("app", msg.clone());
        self.message = Some((msg, true, Instant::now()));
    }

    // ---- files ----------------------------------------------------------

    fn open(&mut self, path: &Path) {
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

    fn open_dialog(&mut self) {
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

    fn load_subtitle_dialog(&mut self) {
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

    fn close(&mut self) {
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

    fn out_dir(&self) -> Option<PathBuf> {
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
    fn is_image(&self) -> bool {
        self.player.file.is_some() && self.player.image
    }

    /// File name (without extension) for a still of the current frame. An image has no
    /// position to put in the name, so it's just the image's own name.
    fn still_base(&self) -> String {
        if self.is_image() {
            self.stem()
        } else {
            expand_template(&self.settings.shot_template, &self.template_vars(&[]))
        }
    }

    fn stem(&self) -> String {
        self.player
            .file
            .as_ref()
            .and_then(|f| f.file_stem())
            .map_or_else(|| "clip".into(), |s| s.to_string_lossy().into_owned())
    }

    // ---- marks ----------------------------------------------------------

    fn has_range(&self) -> bool {
        self.in_point.is_some() || self.out_point.is_some()
    }

    fn clip_range(&self) -> (f64, f64) {
        let start = self.in_point.unwrap_or(0.0);
        let end = self.out_point.unwrap_or(self.player.duration);
        (start, end)
    }

    fn set_looping(&mut self, on: bool) {
        self.looping = on;
        let (a, b) = self.clip_range();
        self.player
            .set_ab_loop((on && self.has_range() && b > a).then_some((a, b)));
    }

    fn set_in_at(&mut self, t: f64) {
        self.in_point = Some(t);
        if self.out_point.is_some_and(|o| o <= t) {
            self.out_point = None;
        }
        self.set_looping(self.looping);
    }

    fn set_out_at(&mut self, t: f64) {
        self.out_point = Some(t);
        if self.in_point.is_some_and(|i| i >= t) {
            self.in_point = None;
        }
        self.set_looping(self.looping);
    }

    fn set_range(&mut self, a: f64, b: f64) {
        self.in_point = Some(a);
        self.out_point = Some(b);
        self.set_looping(self.looping);
    }

    fn mark_subtitle_line(&mut self) {
        let line = self.player.current_sub_line().or_else(|| {
            let t = self.player.time;
            let cue = self.cues.as_ref()?.at(t)?;
            Some((cue.start, cue.end))
        });
        match line {
            Some((a, b)) => {
                self.set_range(a, b);
                self.info(format!("Marked subtitle line ({:.2}s)", b - a));
            }
            None => self.error("No subtitle line on screen"),
        }
    }

    /// Delete the cue selected by clicking it in the timeline (`Action::DeleteSubtitleLine`,
    /// `Delete` by default) — the keyboard-driven counterpart to the timeline's right-click
    /// "Delete subtitle". Deliberately not playhead-based: that would delete whatever line
    /// happened to be on screen, which can change out from under you while playing.
    fn delete_current_subtitle_line(&mut self) {
        match self.timeline.selected_cue {
            Some(idx) => {
                self.delete_cue(idx);
                self.info("Deleted subtitle line");
            }
            None => self.error("Click a subtitle line first to select it"),
        }
    }

    fn delete_cue(&mut self, idx: usize) {
        if let Some(c) = &mut self.cues {
            c.delete(idx);
        }
        self.timeline.cue_removed(idx);
        self.sync_preview_subs();
    }

    fn set_cue_text(&mut self, idx: usize, text: String) {
        if let Some(c) = &mut self.cues {
            c.set_text(idx, text);
        }
        self.sync_preview_subs();
    }

    fn retime_cue(&mut self, idx: usize, a: f64, b: f64) {
        if let Some(c) = &mut self.cues {
            c.retime(idx, a, b);
        }
        self.sync_preview_subs();
    }

    /// Once cues are edited, mpv shows them from a scratch .ass (reusing the original
    /// styles) instead of natively rendering the original track — there's no way to
    /// patch just one line of that in place. Rewritten and reloaded after every further
    /// edit; reverted once the edits no longer apply (track switched).
    fn sync_preview_subs(&mut self) {
        match &self.cues {
            Some(loader) if loader.dirty => {
                if self.preview_subs.is_none() {
                    match PreviewSubs::new() {
                        Ok(preview) => self.preview_subs = Some(preview),
                        Err(e) => {
                            self.error(format!("Could not create subtitle preview: {e:#}"));
                            return;
                        }
                    }
                }
                if let Some(preview) = &mut self.preview_subs {
                    match preview.write(loader) {
                        Ok(()) => self.player.show_edited_subs(preview.path()),
                        Err(e) => self.error(format!("Could not write subtitle preview: {e}")),
                    }
                }
            }
            _ => {
                self.player.hide_edited_subs();
                self.preview_subs = None;
            }
        }
    }

    /// Subtitle mode that actually applies: forced off when no subtitle track is active.
    fn effective_sub_mode(&self, mode: SubMode) -> SubMode {
        if self.player.sid.is_some() {
            mode
        } else {
            SubMode::Off
        }
    }

    // ---- subtitle cues for the timeline ---------------------------------

    /// The cue source matching the current subtitle track, if it's text-based.
    fn cue_source(&self) -> Option<CueSource> {
        let t = self.player.current(TrackKind::Sub)?;
        if t.is_bitmap_sub() {
            return None;
        }
        Some(match &t.external {
            Some(p) => CueSource {
                file: p.clone(),
                ff_index: None,
            },
            None => CueSource {
                file: self.player.file.clone()?,
                ff_index: t.ff_index,
            },
        })
    }

    fn update_cues(&mut self, ctx: &egui::Context) {
        if let Some(c) = &mut self.cues {
            c.poll();
        }
        if !self.settings.show_sub_lane || self.tool_status.ffmpeg.is_err() {
            return;
        }
        let wanted = self.cue_source();
        match (wanted, &self.cues) {
            (Some(w), Some(c)) if c.source == w => return,
            (Some(w), _) => {
                self.cues = Some(CueLoader::spawn(self.tools.ffmpeg.clone(), w, ctx.clone()));
            }
            (None, Some(_)) => self.cues = None,
            (None, None) => return,
        }
        // The track changed: any previous edits/selection no longer apply.
        self.timeline.cues_replaced();
        self.sync_preview_subs();
    }

    /// Subtitle cues are read first so the subtitle lane shows up quickly; thumbnails and the
    /// waveform wait for them instead of competing for the disk.
    fn cues_loading(&self) -> bool {
        self.cues.as_ref().is_some_and(|c| c.loading())
    }

    // ---- export ---------------------------------------------------------

    fn template_vars(&self, extra: &[(&str, String)]) -> Vec<(&'static str, String)> {
        let t = self.player.time;
        let (a, b) = self.clip_range();
        let mut vars = vec![
            ("name", self.stem()),
            ("time", time_tag(t)),
            ("frame", frame_at(t, self.player.fps).to_string()),
            ("start", time_tag(a)),
            ("end", time_tag(b)),
        ];
        for (k, v) in extra {
            if let Some(slot) = vars.iter_mut().find(|(n, _)| n == k) {
                slot.1 = v.clone();
            }
        }
        vars
    }

    fn take_screenshot(&mut self, subs: SubMode) {
        let Some(dir) = self.out_dir() else {
            return self.error("Open a video first");
        };
        let format = self.settings.shot_format;
        let base = self.still_base();
        let variants: &[(bool, &str)] = match self.effective_sub_mode(subs) {
            SubMode::Off => &[(false, "")],
            SubMode::Burned => &[(true, "")],
            SubMode::Both => &[(true, "_subbed"), (false, "_raw")],
        };
        if self.settings.shot_anime4k.enabled {
            for &(burn, suffix) in variants {
                let destination =
                    self.available_output(&dir, &format!("{base}{suffix}"), format.ext());
                if let Err(error) = self.queue_upscaled_frame(burn, Some(destination)) {
                    return self.error(error);
                }
            }
            self.info("Anime4K screenshot queued");
            return;
        }
        if self.settings.shot_crop
            && let Some(crop) = self.view_crop()
        {
            return self.cropped_screenshot(crop, variants, &dir, &base);
        }
        let mut saved = Vec::new();
        for &(subs, suffix) in variants {
            let path = self.available_output(&dir, &format!("{base}{suffix}"), format.ext());
            if let Err(e) = self.player.screenshot(&path, format, subs) {
                return self.error(format!("{e:#}"));
            }
            log::info("app", format!("screenshot {}", path.display()));
            saved.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
        self.play_sound(Sound::Screenshot);
        self.info(format!("Saved {}", saved.join(", ")));
    }

    fn queue_upscaled_frame(&mut self, burn: bool, output: Option<PathBuf>) -> Result<(), String> {
        let (input, frame) = self.capture_frame(burn)?;
        self.submit(ExportJob::Image(export::anime4k::Job {
            input,
            frame,
            output,
            options: self.settings.shot_anime4k,
        }));
        Ok(())
    }

    /// The frame on screen (only its visible part when cropping is on) for a background job,
    /// and the video it came from.
    fn capture_frame(&mut self, burn: bool) -> Result<(PathBuf, export::anime4k::Frame), String> {
        use export::anime4k::Frame;

        let input = self.player.file.clone().ok_or("Open a video first")?;
        let frame = if self.settings.shot_crop
            && let Some(crop) = self.view_crop()
        {
            if self.tool_status.ffmpeg.is_err() {
                return Err("Cropped screenshots need ffmpeg".into());
            }
            Frame::Extract(StillJob {
                input: input.clone(),
                time: self.player.time,
                fps: self.player.fps,
                crop: Some(crop),
                subs: if burn { self.sub_source()? } else { None },
                output: PathBuf::new(),
            })
        } else {
            let scratch = export::Scratch::new(&std::env::temp_dir(), self.next_job_id)
                .map_err(|error| error.to_string())?;
            let path = scratch.path.join("capture.png");
            self.player
                .screenshot(&path, crate::settings::ShotFormat::Png, burn)
                .map_err(|error| format!("{error:#}"))?;
            Frame::Captured(
                std::fs::read(path)
                    .map_err(|error| error.to_string())?
                    .into(),
            )
        };
        Ok((input, frame))
    }

    /// Screenshot of just the zoomed-in part of the frame, rendered by ffmpeg (mpv's own
    /// screenshots are always the full frame). Runs in the background; `poll_screenshots`
    /// reports the result.
    fn cropped_screenshot(
        &mut self,
        crop: Crop,
        variants: &[(bool, &str)],
        dir: &Path,
        base: &str,
    ) {
        let (Some(input), Ok(_)) = (self.player.file.clone(), &self.tool_status.ffmpeg) else {
            return self.error("Cropped screenshots need ffmpeg");
        };
        let subs = match self.sub_source() {
            Ok(s) => s,
            Err(e) => return self.error(e),
        };
        let jobs: Vec<StillJob> = variants
            .iter()
            .map(|&(burn, suffix)| StillJob {
                input: input.clone(),
                time: self.player.time,
                fps: self.player.fps,
                crop: Some(crop),
                subs: if burn { subs.clone() } else { None },
                output: self.available_output(
                    dir,
                    &format!("{base}{suffix}"),
                    self.settings.shot_format.ext(),
                ),
            })
            .collect();
        let ffmpeg = self.tools.ffmpeg.clone();
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            let mut saved = Vec::new();
            for job in jobs {
                if let Err(e) = export::run_still(&ffmpeg, &job) {
                    let _ = tx.send(Err(e));
                    return;
                }
                saved.push(
                    job.output
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            let _ = tx.send(Ok(saved));
        });
        self.shot_rx = Some(rx);
        self.info(format!("Saving {}×{} crop…", crop.width, crop.height));
    }

    fn poll_screenshots(&mut self) {
        let Some(rx) = &self.shot_rx else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.shot_rx = None;
        match result {
            Ok(saved) => {
                self.play_sound(Sound::Screenshot);
                self.info(format!("Saved {}", saved.join(", ")));
            }
            Err(e) => self.error(format!("Screenshot failed: {e}")),
        }
    }

    fn sub_source(&self) -> Result<Option<SubSource>, String> {
        let Some(track) = self.player.current(TrackKind::Sub) else {
            return Ok(None);
        };
        let input = self.player.file.clone().unwrap_or_default();
        if track.is_bitmap_sub() {
            if track.external.is_some() {
                return Err("Burning external image-based subtitles isn't supported".into());
            }
            let ff_index = track.ff_index.ok_or("Subtitle track has no stream index")?;
            return Ok(Some(SubSource::Bitmap { ff_index }));
        }
        // Edited cues (delete/retime/edit text) for the current track — burn those in
        // instead of the original file, by writing them to a scratch .ass that reuses
        // the original style definitions. Only kicks in once actually edited, so an
        // untouched track keeps its original styling exactly.
        if let Some(loader) = &self.cues
            && loader.dirty
            && !loader.loading()
            && self.cue_source().is_some_and(|w| w == loader.source)
        {
            let mut data = Vec::new();
            loader.write_ass(&mut data).map_err(|e| e.to_string())?;
            return Ok(Some(SubSource::Edited(data.into())));
        }
        Ok(Some(match &track.external {
            Some(path) => SubSource::Text {
                path: path.clone(),
                stream: 0,
            },
            None => SubSource::Text {
                path: input,
                stream: relative_sub_index(&self.player.tracks, track),
            },
        }))
    }

    fn export_clip(&mut self, copy: bool) {
        let (Some(input), Some(dir)) = (self.player.file.clone(), self.out_dir()) else {
            return self.error("Open a video first");
        };
        if self.tool_status.ffmpeg.is_err() {
            return self.error("ffmpeg not found — see Options → Export");
        }
        if !self.has_range() {
            return self.error("Set an In and/or Out point first (I / O, or X on a subtitle line)");
        }
        let (start, end) = self.clip_range();
        if end - start < 0.05 {
            return self.error("The In→Out range is empty");
        }

        let s = &self.settings;
        let format = s.clip_format;
        if format.is_frames() && copy {
            return self
                .error("PNG frames export to a folder; they can't be copied to the clipboard");
        }
        let stream_copy = s.clip_stream_copy && format.supports_stream_copy();
        let audio_ff_index = (s.include_audio && format.has_audio())
            .then(|| self.player.current(TrackKind::Audio)?.ff_index)
            .flatten();
        let base = ClipJob {
            // The sidebar hides Anime4K for PNG frames.
            anime4k: if format.is_frames() {
                Default::default()
            } else {
                s.clip_anime4k
            },
            input,
            start,
            end,
            format,
            stream_copy,
            quality: s.quality,
            target_mb: (s.use_target_size && format.supports_target_size()).then_some(s.target_mb),
            audio_ff_index,
            subs: None,
            crop: if s.clip_crop { self.view_crop() } else { None },
            max_height: match format {
                ClipFormat::Gif => s.anim_height,
                ClipFormat::Webp => s.webp_height,
                ClipFormat::Frames => s.frames.height,
                _ => s.max_height,
            },
            src_height: self.player.video_height,
            max_fps: s.max_fps,
            src_fps: Some(self.player.fps),
            fps: s.anim_fps,
            anim: s.anim,
            encoder: s.encoder.clone(),
            use_gifsicle: self.tools.gifsicle.is_some(),
            loop_count: if format.is_frames() {
                1
            } else {
                s.loop_count.max(1)
            },
            frame_step: s.frames.step(self.player.fps),
            frame_prefix: None,
            output: PathBuf::new(),
        };
        if let Err(e) = base.target_video_kbps() {
            return self.error(format!("{e:#}"));
        }

        let mode = if stream_copy {
            SubMode::Off
        } else {
            self.effective_sub_mode(s.clip_subs)
        };
        let subs = match mode {
            SubMode::Off => None,
            _ => match self.sub_source() {
                Ok(src) => src,
                Err(e) => return self.error(e),
            },
        };
        let variants: Vec<(Option<SubSource>, &str)> = match (mode, subs) {
            (SubMode::Burned, Some(src)) => vec![(Some(src), "")],
            (SubMode::Both, Some(src)) => vec![(Some(src), "_subbed"), (None, "_raw")],
            _ => vec![(None, "")],
        };

        let stem = expand_template(&self.settings.clip_template, &self.template_vars(&[]));
        let mut copy_jobs = Vec::new();
        for (subs, suffix) in variants {
            let output = self.available_output(&dir, &format!("{stem}{suffix}"), format.ext());
            let job = ClipJob {
                subs,
                output,
                ..base.clone()
            };
            let copy_path = copy.then(|| job.output.clone());
            let id = self.submit(ExportJob::Clip(job));
            if let Some(path) = copy_path {
                copy_jobs.push((id, path));
            }
        }
        if copy {
            self.clipboard.queue_clips(copy_jobs);
        }
        let n = self.jobs_active();
        self.info(format!("Export queued ({n} in queue) — see the Queue tab"));
    }

    fn export_subtitles(&mut self) {
        let Some(loader) = &self.cues else {
            return self.error("No subtitles loaded — show the Subtitles lane first");
        };
        if loader.cues.is_empty() {
            return self.error("No subtitle lines to save");
        }
        let Some(path) = self
            .file_dialog
            .clone()
            .set_file_name("subtitles.ass")
            .add_filter("Advanced SubStation Alpha", &["ass"])
            .save_file()
        else {
            return;
        };
        match loader.write_to(&path) {
            Ok(()) => self.info(format!("Saved {}", path.display())),
            Err(e) => self.error(format!("Couldn't save subtitles: {e}")),
        }
    }

    fn available_output(&self, dir: &Path, stem: &str, extension: &str) -> PathBuf {
        unique_path_avoiding(dir, stem, extension, |path| {
            self.jobs.iter().any(|entry| {
                matches!(entry.state, JobState::Queued | JobState::Running { .. })
                    && entry.output.as_deref() == Some(path)
            })
        })
    }

    fn submit(&mut self, job: ExportJob) -> u64 {
        let id = self.next_job_id;
        self.next_job_id += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let output = job.output().map(Path::to_path_buf);
        let name = match &job {
            ExportJob::InstallModel(install) => format!("Install {}", install.spec.name),
            _ => output.as_deref().and_then(Path::file_name).map_or_else(
                || "Copy Frame".into(),
                |name| name.to_string_lossy().into_owned(),
            ),
        };
        let details = match &job {
            ExportJob::Clip(clip) => Some(format!(
                "{} · {} → {}",
                clip.format.short(),
                fmt_time(clip.start),
                fmt_time(clip.end),
            )),
            ExportJob::Image(_) => None,
            ExportJob::Infer(infer) => Some(infer.label()),
            ExportJob::InstallModel(install) => Some(format!(
                "{} · {}",
                install.spec.task.label(),
                crate::util::human_size(install.spec.download_size())
            )),
            ExportJob::StitchFrames(frames) => frames
                .range()
                .map(|(a, b)| format!("Stitch frames · {} → {}", fmt_time(a), fmt_time(b))),
        };
        log::info("export", format!("queued {name}"));
        let done = if matches!(job, ExportJob::InstallModel(_)) {
            "Installed"
        } else {
            "Copied"
        };
        self.runner.submit(id, job.clone(), cancel.clone());
        self.jobs.push(JobView {
            id,
            name,
            output,
            details,
            retry: Some(job),
            progress: 0.0,
            state: JobState::Queued,
            cancel,
            started: None,
            elapsed: None,
            size: None,
            done,
        });
        id
    }

    fn play_sound(&self, sound: Sound) {
        if self.settings.sounds && self.script.is_none() {
            self.sounds.play(sound, self.settings.sound_volume);
        }
    }

    fn poll_jobs(&mut self) {
        let mut failed = false;
        let mut finished = false;
        while let Ok(ev) = self.runner.events.try_recv() {
            let Some(ev) = self.stitch_event(ev) else {
                continue;
            };
            let id = match &ev {
                JobEvent::Stitched { .. } => continue,
                JobEvent::Progress { id, .. } | JobEvent::Finished { id, .. } => *id,
            };
            let Some(index) = self.jobs.iter().position(|job| job.id == id) else {
                continue;
            };
            match ev {
                JobEvent::Stitched { .. } => unreachable!(),
                JobEvent::Progress {
                    fraction,
                    overall,
                    stage,
                    ..
                } => {
                    let job = &mut self.jobs[index];
                    job.started.get_or_insert_with(Instant::now);
                    job.progress = overall;
                    job.state = JobState::Running {
                        stage,
                        step: fraction,
                    };
                }
                JobEvent::Finished { result, .. } => {
                    let result = result.and_then(|image| {
                        if let Some(image) = image {
                            if self.jobs[index].cancel.load(Ordering::Relaxed) {
                                return Err("cancelled".into());
                            }
                            self.set_clipboard_image(image)
                                .map_err(|error| format!("Could not copy image: {error}"))?;
                        }
                        Ok(())
                    });
                    self.clipboard.clip_finished(id, result.is_ok());
                    let job = &mut self.jobs[index];
                    job.elapsed = job.started.map(|s| s.elapsed());
                    finished = true;
                    job.state = match result {
                        Ok(()) => {
                            job.retry = None;
                            job.size = job.output.as_deref().and_then(|path| {
                                let metadata = std::fs::metadata(path).ok()?;
                                if metadata.is_dir() {
                                    export::frames::folder_size(path)
                                } else {
                                    Some(metadata.len())
                                }
                            });
                            JobState::Done
                        }
                        Err(e) => {
                            failed |= e != "cancelled";
                            JobState::Failed(e)
                        }
                    }
                }
            }
        }
        // One chime when the whole queue is through; failures sound right away.
        if failed {
            self.play_sound(Sound::ExportFailed);
        } else if finished && self.jobs_active() == 0 {
            self.play_sound(Sound::ExportDone);
        }
    }

    fn finish_jobs(&mut self) {
        for job in &self.jobs {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.stitch.cancel();
        // Drain completions through the normal handler so stitch events cannot
        // swallow export completions. Workers reap children and drop staging guards.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.jobs_active() > 0 || self.stitch.progress().is_some() {
            self.poll_jobs();
            self.sync_automation_jobs();
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn jobs_active(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Queued | JobState::Running { .. }))
            .count()
    }

    fn redetect_tools(&mut self, ctx: &egui::Context) {
        if self.jobs_active() > 0 || self.stitch.progress().is_some() {
            return self.error("Wait for running exports and stitches to finish first");
        }
        // Replacing the receiver discards any older probe's result.
        self.tool_probe = Some(spawn_tool_probe(tool_paths(&self.settings), ctx.clone()));
        self.tool_status = checking_tools();
    }

    fn poll_tools(&mut self, ctx: &egui::Context) {
        // Do not replace a runner while it still owns work (including PSD saves).
        if self.jobs_active() > 0 || self.stitch.progress().is_some() {
            return;
        }
        let Some(rx) = &self.tool_probe else {
            return;
        };
        match rx.try_recv() {
            Ok((tools, status)) => {
                self.runner = Runner::new(tools.clone(), ctx.clone());
                self.tools = tools;
                self.tool_status = status;
                self.tool_probe = None;
            }
            Err(crossbeam_channel::TryRecvError::Empty) => {}
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                self.tool_probe = None;
                self.tool_status.ffmpeg =
                    Err("External tool detection stopped unexpectedly".into());
            }
        }
    }

    // ---- actions --------------------------------------------------------

    /// Start/stop/change shuttle playback. Forwards uses mpv's speed; backwards is done by
    /// seeking (mpv's reverse playback is very slow), see `tick_playback`.
    fn set_shuttle(&mut self, speed: f64) {
        let was = self.shuttle;
        self.shuttle = speed;
        self.play_until = None;
        if speed > 0.0 {
            self.player.set_speed(speed);
            self.player.set_mute(speed > 2.0);
            self.player.set_pause(false);
        } else {
            self.player.set_speed(1.0);
            self.player.set_mute(false);
            self.player.set_pause(true);
            if speed < 0.0 && was >= 0.0 {
                self.reverse_pos = self.player.time;
            }
        }
    }

    /// Move the shuttle `steps` speed levels up (towards fast forward) or down.
    fn nudge_shuttle(&mut self, steps: i32) {
        let levels = widgets::SHUTTLE_STEPS;
        let current = levels
            .iter()
            .enumerate()
            .min_by(|a, b| {
                (a.1 - self.shuttle)
                    .abs()
                    .total_cmp(&(b.1 - self.shuttle).abs())
            })
            .map_or(levels.len() / 2, |(i, _)| i) as i32;
        let next = (current + steps).clamp(0, levels.len() as i32 - 1) as usize;
        self.set_shuttle(levels[next]);
    }

    fn stop_shuttle(&mut self) {
        if self.shuttle != 0.0 {
            self.set_shuttle(0.0);
        }
    }

    /// Play from `a` to `b` once, then pause.
    fn play_range(&mut self, a: f64, b: f64) {
        self.stop_shuttle();
        self.player.seek(a, true);
        self.player.set_pause(false);
        self.play_until = Some((b, Instant::now()));
    }

    /// Preview the whole marked clip: play from In through to Out (or the end, if no
    /// Out is set), then pause.
    fn play_from_in(&mut self) {
        let Some(a) = self.in_point else {
            return self.error("Set an In point first");
        };
        let b = self.out_point.unwrap_or(self.player.duration);
        self.play_range(a, b);
    }

    /// Preview where the Out point lands: play from the playhead to Out, then pause,
    /// without jumping back to In first.
    fn play_to_out(&mut self) {
        let Some(b) = self.out_point else {
            return self.error("Set an Out point first");
        };
        let a = self.player.time;
        if a >= b {
            return self.error("Already past the Out point");
        }
        self.play_range(a, b);
    }

    /// Per-frame playback bookkeeping: reverse shuttle and play-a-line.
    fn tick_playback(&mut self, ctx: &egui::Context) {
        if self.shuttle < 0.0 {
            let dt = ctx.input(|i| i.stable_dt).min(0.1) as f64;
            self.reverse_pos = (self.reverse_pos + self.shuttle * dt).max(0.0);
            // Exact frames at slow speeds; nearest keyframes when going fast.
            self.player
                .seek(self.reverse_pos, self.shuttle.abs() <= 1.0);
            if self.reverse_pos <= 0.0 {
                self.set_shuttle(0.0);
            }
            ctx.request_repaint();
        }
        if let Some((end, started)) = self.play_until {
            let frame = 1.0 / self.player.fps;
            if self.player.time >= end - frame / 2.0 {
                self.player.set_pause(true);
                self.play_until = None;
            } else if self.player.paused && started.elapsed() > Duration::from_millis(500) {
                // Paused by the user.
                self.play_until = None;
            } else {
                ctx.request_repaint();
            }
        }
    }

    fn run_action(&mut self, ctx: &egui::Context, action: Action) {
        use Action::*;
        if self.is_image() && action.needs_video() {
            if matches!(
                action,
                AutoStitch | StitchSelection | FindScenes | ExportClip | CopyClip | ExportSubtitles
            ) {
                self.error(format!("{} needs a video", action.label()));
            }
            return;
        }
        // Any other transport action takes over from the shuttle / play-a-line.
        if matches!(
            action,
            PlayPause
                | FrameBack
                | FrameForward
                | SeekBackSmall
                | SeekForwardSmall
                | SeekBackBig
                | SeekForwardBig
                | PrevSubtitle
                | NextSubtitle
                | GoToIn
                | GoToOut
        ) {
            self.play_until = None;
            if self.shuttle != 0.0 {
                self.stop_shuttle();
                if action == PlayPause {
                    return; // stopping the shuttle is the pause
                }
            }
        }
        let s = &self.settings;
        let (short, medium, long) = (s.step_short, s.step_medium, s.step_long);
        match action {
            Action::Open => self.open_dialog(),
            Action::Close => self.close(),
            Action::LoadSubtitle => self.load_subtitle_dialog(),
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Options => self.ui.show_options = !self.ui.show_options,
            Action::Docs => self.ui.show_docs = !self.ui.show_docs,
            Action::PlayPause => self.player.toggle_pause(),
            Action::FrameBack => self.step(short, -1.0),
            Action::FrameForward => self.step(short, 1.0),
            Action::SeekBackSmall => self.step(medium, -1.0),
            Action::SeekForwardSmall => self.step(medium, 1.0),
            Action::SeekBackBig => self.step(long, -1.0),
            Action::SeekForwardBig => self.step(long, 1.0),
            Action::ShuttleForward => {
                let s = self.shuttle;
                self.set_shuttle(if s <= 0.0 {
                    1.0
                } else {
                    (s * 2.0).min(widgets::MAX_SHUTTLE_SPEED)
                });
            }
            Action::ShuttleBack => {
                let s = self.shuttle;
                self.set_shuttle(if s >= 0.0 {
                    -1.0
                } else {
                    (s * 2.0).max(-widgets::MAX_SHUTTLE_SPEED)
                });
            }
            Action::ShuttleStop => self.set_shuttle(0.0),
            Action::ToggleSubtitles => {
                self.settings.show_subs_preview = !self.settings.show_subs_preview;
                self.player
                    .set_sub_visibility(self.settings.show_subs_preview);
            }
            Action::PrevSubtitle => self.player.sub_seek(false),
            Action::PrevScene => self.step_scene(false),
            Action::NextScene => self.step_scene(true),
            Action::FindScenes => self.find_scenes(ctx),
            Action::NextSubtitle => self.player.sub_seek(true),
            Action::SetIn => self.set_in_at(self.player.time),
            Action::SetOut => self.set_out_at(self.player.time),
            Action::MarkSubtitleLine => self.mark_subtitle_line(),
            Action::DeleteSubtitleLine => self.delete_current_subtitle_line(),
            Action::ClearInOut => {
                self.in_point = None;
                self.out_point = None;
                self.set_looping(false);
            }
            Action::GoToIn => {
                if let Some(t) = self.in_point {
                    self.player.seek(t, true);
                }
            }
            Action::GoToOut => {
                if let Some(t) = self.out_point {
                    self.player.seek(t, true);
                }
            }
            Action::PlayFromIn => self.play_from_in(),
            Action::PlayToOut => self.play_to_out(),
            Action::ToggleLoop => self.set_looping(!self.looping),
            Action::Screenshot => self.take_screenshot(self.settings.shot_subs),
            Action::AutoStitch => self.start_stitch(ctx, false),
            Action::StitchSelection => self.start_stitch(ctx, true),
            Action::ScreenshotClean => self.take_screenshot(SubMode::Off),
            Action::Fullscreen => {
                let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
            }
            Action::ExportClip => self.export_clip(false),
            Action::CopyClip => self.export_clip(true),
            Action::CopyScreenshot => self.copy_screenshot(ctx),
            Action::CopyStitch => self.copy_stitch(ctx),
            Action::AiRun => self.run_ai(ai::AiOutput::Save),
            Action::AiCopy => self.run_ai(ai::AiOutput::Copy),
            Action::AiPsd => self.run_ai(ai::AiOutput::Psd),
            Action::AiPreview => self.toggle_ai_preview(ctx),
            Action::ExportSubtitles => self.export_subtitles(),
            Action::ToggleDock => {
                self.settings.show_inspector = true;
                self.settings.side_tab = if self.settings.side_tab == SideTab::Queue {
                    SideTab::Capture
                } else {
                    SideTab::Queue
                };
            }
            Action::ViewZoomIn => self.zoom_view_by(1.25),
            Action::ViewZoomOut => self.zoom_view_by(0.8),
            Action::ViewZoomFit => self.reset_view_zoom(),
            Action::ZoomIn => self.timeline.zoom(0.5, None, self.player.duration),
            Action::ZoomOut => self.timeline.zoom(2.0, None, self.player.duration),
            Action::ZoomFit => self.timeline.fit(),
        }
    }

    /// Move by a configured step; frame steps pause playback like an editor does.
    fn step(&mut self, step: Step, direction: f64) {
        match step.unit {
            StepUnit::Frames => {
                self.player.set_pause(true);
                self.player
                    .step_frames((step.amount.round().max(1.0) * direction) as i64);
            }
            StepUnit::Seconds => self.player.seek_relative(step.amount * direction),
        }
    }

    /// (Re)load the waveform when the file or the audio track changes.
    fn update_waveform(&mut self, ctx: &egui::Context) {
        if let Some(w) = &mut self.waveform {
            w.poll();
        }
        if !self.settings.show_audio_lane
            || self.tool_status.ffmpeg.is_err()
            || self.cues_loading()
            || self.is_image()
        {
            return;
        }
        let wanted = self.player.file.clone().zip(
            self.player
                .current(TrackKind::Audio)
                .filter(|t| t.external.is_none())
                .and_then(|t| t.ff_index),
        );
        match (wanted, &self.waveform) {
            (Some((file, ff)), Some(w)) if w.matches(&file, ff) => {}
            (Some((file, ff)), _) => {
                self.waveform = Some(Waveform::spawn(
                    self.tools.ffmpeg.clone(),
                    file,
                    ff,
                    ctx.clone(),
                ));
            }
            (None, _) => self.waveform = None,
        }
    }

    fn update_thumbs(&mut self, ctx: &egui::Context) {
        if let Some(t) = &mut self.thumbs {
            t.poll();
        }
        let (Some(file), Some(w), Some(h)) = (
            &self.player.file,
            self.player.video_width,
            self.player.video_height,
        ) else {
            return;
        };
        if self.tool_status.ffmpeg.is_err()
            || self.cues_loading()
            || self.is_image()
            || self.thumbs.as_ref().is_some_and(|t| t.matches(file))
        {
            return;
        }
        self.thumbs = Some(Thumbs::new(
            self.tools.ffmpeg.clone(),
            file.clone(),
            w,
            h,
            self.player.fps,
            ctx.clone(),
        ));
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped {
            if path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| {
                    SUBTITLE_EXTENSIONS
                        .iter()
                        .any(|known| ext.eq_ignore_ascii_case(known))
                })
            {
                if let Err(e) = self.player.add_sub(&path) {
                    self.error(format!("Could not load subtitles: {e:#}"));
                }
            } else {
                self.open(&path);
            }
        }

        // Shortcut recording belongs to the settings viewport. Never let those keys
        // also trigger media actions in the main viewport.
        if self.ui.capturing.is_some() {
            return;
        }

        if ctx.egui_wants_keyboard_input() {
            return;
        }
        self.handle_paste(ctx);
        let actions = self.settings.keymap.triggered(ctx);
        if !actions.is_empty() {
            // A focused button would also react to Space/Enter and undo the shortcut.
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        for action in actions {
            self.run_action(ctx, action);
        }
    }

    // ---- small shared widgets --------------------------------------------

    /// Button showing its shortcut; queues the action when clicked.
    fn action_button(&mut self, ui: &mut egui::Ui, action: Action, label: &str) -> egui::Response {
        let shortcut = self.settings.keymap.text(action);
        let tip = if shortcut.is_empty() {
            action.label().to_string()
        } else {
            format!("{} ({shortcut})", action.label())
        };
        let r = ui.button(label).on_hover_text(tip);
        if r.clicked() {
            self.pending.push(action);
        }
        r
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        ui.horizontal(|ui| {
            if let Some((msg, is_err, when)) = &self.message
                && when.elapsed() < Duration::from_secs(10)
            {
                let icon = if *is_err { icon::WARNING } else { icon::CHECK };
                ui.colored_label(
                    if *is_err { p.error } else { p.ok },
                    format!("{icon} {msg}"),
                );
            } else if let Some(f) = &self.player.file {
                ui.weak(f.display().to_string());
            } else {
                ui.weak("Nothing open");
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Timeline zoom, like an editor's bottom-right zoom slider.
                let duration = self.player.duration;
                if !self.is_image() {
                    ui.add_enabled_ui(duration > 0.0, |ui| {
                        if ui
                            .small_button(icon::ZOOM_IN)
                            .on_hover_text("Zoom timeline in")
                            .clicked()
                        {
                            self.pending.push(Action::ZoomIn);
                        }
                        let mut level = self.timeline.zoom_level(duration);
                        let slider = egui::Slider::new(&mut level, 0.0..=1.0).show_value(false);
                        if ui
                            .add_sized([110.0, 16.0], slider)
                            .on_hover_text("Timeline zoom (Ctrl+wheel over the timeline)")
                            .changed()
                        {
                            let anchor = self.player.time;
                            self.timeline.set_zoom_level(level, anchor, duration);
                        }
                        if ui
                            .small_button(icon::ZOOM_OUT)
                            .on_hover_text("Zoom timeline out")
                            .clicked()
                        {
                            self.pending.push(Action::ZoomOut);
                        }
                        if ui
                            .small_button(icon::FIT)
                            .on_hover_text("Fit whole file")
                            .clicked()
                        {
                            self.pending.push(Action::ZoomFit);
                        }
                    });
                    ui.separator();
                }
                let errors = log::unseen_errors();
                if errors > 0
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{} {errors}", icon::WARNING)).color(p.error),
                            )
                            .small(),
                        )
                        .on_hover_text("Errors logged — open the Logs tab")
                        .clicked()
                {
                    self.settings.show_inspector = true;
                    self.settings.side_tab = SideTab::Logs;
                }
                if let Some((progress, label)) = self.queue_progress() {
                    let r = ui
                        .add(egui::Label::new(label).sense(egui::Sense::click()))
                        .on_hover_text("Open the Queue");
                    let wheel = widgets::progress_ring(ui, progress, 16.0, p.accent, p.bg3);
                    if r.clicked() || wheel.clicked() {
                        self.settings.show_inspector = true;
                        self.settings.side_tab = SideTab::Queue;
                    }
                }
                if let crate::update::State::Available(r) = &self.updater.state
                    && self.settings.skipped_version.as_deref() != Some(r.version.as_str())
                {
                    let text = RichText::new(format!("{} Update to {}", icon::DOWNLOAD, r.version))
                        .color(p.accent);
                    if ui.add(egui::Button::new(text).small()).clicked() {
                        self.ui.show_update = true;
                    }
                    ui.separator();
                }
                let tasks = self.background_tasks();
                if !tasks.is_empty() {
                    ui.separator();
                    let label = tasks
                        .iter()
                        .map(|(name, progress)| match progress {
                            Some(f) => format!("{name} {:.0}%", f * 100.0),
                            None => format!("{name}…"),
                        })
                        .collect::<Vec<_>>()
                        .join(" · ");
                    ui.weak(label);
                    // A real percentage only when it's the sole task.
                    let progress = match tasks.as_slice() {
                        [(_, p)] => *p,
                        _ => None,
                    };
                    widgets::progress_ring(ui, progress, 14.0, p.fg_dim, p.bg3);
                }
                if self.tool_probe.is_none() && self.tool_status.ffmpeg.is_err() {
                    ui.colored_label(p.error, format!("{} ffmpeg not found", icon::WARNING));
                }
            });
        });
    }

    /// "episode.mkv — Weebshot" while a file is open.
    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = match self.player.file.as_ref().and_then(|f| f.file_name()) {
            Some(name) => format!("{} — Weebshot", name.to_string_lossy()),
            None => "Weebshot".to_string(),
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    /// Background work for the open file: (label, progress if measurable).
    fn background_tasks(&self) -> Vec<(&'static str, Option<f32>)> {
        let mut tasks = Vec::new();
        if self.tool_probe.is_some() {
            tasks.push(("Checking external tools", None));
        }
        if let Some(progress) = self.stitch.progress() {
            tasks.push(("Auto Stitch", Some(progress)));
        }
        if let Some(progress) = self.scenes.progress() {
            tasks.push(("Finding stitchable scenes", Some(progress)));
        }
        if self.thumbs.as_ref().is_some_and(|t| t.busy()) {
            tasks.push(("Generating thumbnails", None));
        }
        if let Some(w) = self.waveform.as_ref().filter(|w| w.loading()) {
            tasks.push(("Reading audio", Some(w.progress(self.player.duration))));
        }
        if self.cues.as_ref().is_some_and(|c| c.loading()) {
            tasks.push(("Reading subtitles", None));
        }
        tasks
    }

    /// Overall progress of the running export (`None` inside = indeterminate) and a label;
    /// `None` when the queue is idle.
    fn queue_progress(&self) -> Option<(Option<f32>, String)> {
        let active = self.jobs_active();
        let running = self
            .jobs
            .iter()
            .find(|j| matches!(j.state, JobState::Running { .. }))?;
        let JobState::Running { stage, step } = &running.state else {
            return None;
        };
        let progress = step.map(|_| running.progress);
        let pct = progress.map_or(String::new(), |p| format!(" {:.0}%", p * 100.0));
        let more = if active > 1 {
            format!(" (+{} queued)", active - 1)
        } else {
            String::new()
        };
        Some((progress, format!("{stage}{pct}{more}")))
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // eframe skips ui() for hidden/minimized windows. IPC wakes this
        // callback too, so GUI commands and asynchronous completions must be
        // drained here rather than depending on a visible repaint.
        self.poll_tools(ctx);
        self.player.poll();
        // A pasted picture's temp file isn't worth remembering.
        if let Some(path) = self.player.take_loaded_file()
            && !path.starts_with(clipboard::pasted_dir())
        {
            self.settings.push_recent(path);
        }
        if let Some(error) = self.player.take_load_error() {
            self.close();
            self.error(error);
        }
        self.poll_automation(ctx);
        self.poll_jobs();
        self.poll_screenshots();
        self.poll_clipboard();
        self.poll_ai_preview(ctx);
        self.update_window_title(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_cues(&ctx);
        self.update_thumbs(&ctx);
        self.update_waveform(&ctx);
        self.poll_updater(&ctx);
        self.poll_scenes();
        if self.script.is_none() {
            self.handle_input(&ctx);
        }
        self.tick_playback(&ctx);

        let panel_frame = egui::Frame::new()
            .fill(self.palette.bg1)
            .inner_margin(egui::Margin::symmetric(6, 3));

        egui::Panel::top("menu")
            .frame(panel_frame)
            .show(ui, |ui| self.menu_bar(ui));
        egui::Panel::bottom("status")
            .frame(panel_frame)
            .show(ui, |ui| self.status_bar(ui));
        // A still image has no timeline.
        if !self.is_image() {
            let fitted = timeline::fitted_height(
                self.settings.show_audio_lane,
                self.settings.show_sub_lane,
                self.timeline.sub_rows(),
                self.scenes.has_lane(),
            );
            egui::Panel::bottom("timeline")
                .resizable(true)
                .default_size(fitted)
                .min_size(fitted.min(140.0))
                .frame(
                    egui::Frame::new()
                        .fill(self.palette.bg1)
                        .inner_margin(egui::Margin::symmetric(6, 4)),
                )
                .show(ui, |ui| self.timeline_panel(ui));
        }
        if self.settings.show_inspector {
            let max_width = (ui.available_width() - 360.0).max(280.0);
            egui::Panel::right("side")
                .resizable(true)
                .default_size(440.0)
                .size_range(280.0..=max_width)
                .frame(
                    egui::Frame::new()
                        .fill(self.palette.bg1)
                        .inner_margin(egui::Margin::same(8)),
                )
                .show(ui, |ui| self.side_panel(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(self.palette.bg0))
            .show(ui, |ui| self.viewer(ui));

        self.options_window(&ctx);
        self.docs_window(&ctx);
        self.about_window(&ctx);
        self.update_window(&ctx);
        self.stitch_window(&ctx);

        for action in std::mem::take(&mut self.pending) {
            self.run_action(&ctx, action);
        }
        if self.script.is_some() {
            self.run_script(&ctx);
        }

        // Keep the clock ticking even if no new video frame arrives.
        if !self.player.paused || self.jobs_active() > 0 {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.script.is_some() {
            return;
        }
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }

    /// The docs screenshot run must not pick up (or overwrite) the user's panel sizes.
    fn persist_egui_memory(&self) -> bool {
        self.script.is_none()
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.finish_jobs();
        self.player.hide_edited_subs();
        self.preview_subs = None;
        self.player.destroy_gl(gl);
    }
}

/// The window icon (the mascot), decoded once.
pub fn app_icon() -> Arc<egui::IconData> {
    static ICON: std::sync::OnceLock<Arc<egui::IconData>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        Arc::new(
            eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon.png"))
                .unwrap_or_default(),
        )
    })
    .clone()
}

/// Show `add` in its own native OS window (title bar, close button, resizing by the OS).
/// Returns `false` once the user closes it.
fn native_window(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    size: [f32; 2],
    min_size: [f32; 2],
    mut add: impl FnMut(&mut egui::Ui),
) -> bool {
    let viewport_id = egui::ViewportId::from_hash_of(id);
    // Raise the window when it opens (it wasn't shown last frame): some window managers
    // otherwise leave a new window behind the one that was clicked to open it.
    let frame = ctx.cumulative_frame_nr();
    let last_shown = egui::Id::unique(("native_window_last_frame", id));
    let opened = ctx
        .data(|d| d.get_temp::<u64>(last_shown))
        .is_none_or(|last| last + 1 < frame);
    ctx.data_mut(|d| d.insert_temp(last_shown, frame));
    if opened {
        ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
    }
    ctx.show_viewport_immediate(
        viewport_id,
        // A missing app id makes Wayland compositors treat these as unrelated
        // windows, so focus-stealing prevention can leave them behind the editor.
        egui::ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_title(title)
            .with_icon(app_icon())
            .with_inner_size(size)
            .with_min_inner_size(min_size),
        |ui, _class| {
            add(ui);
            !ui.ctx().input(|i| i.viewport().close_requested())
        },
    )
}

/// Small colored dot used in lists.
fn dot(ui: &mut egui::Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, color);
}
