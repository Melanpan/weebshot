//! libmpv playback, rendered into the egui window through mpv's OpenGL render API.

use std::ffi::{CStr, CString, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use eframe::egui;
use eframe::egui_glow;
use eframe::glow::{self, HasContext};
use libmpv2::render::{OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType};
use libmpv2::{Format, Mpv};

/// Value of an observed property change.
enum PropValue {
    None,
    Str(String),
    Flag(bool),
    Int64(i64),
    Double(f64),
}

impl PropValue {
    /// # Safety
    /// `prop` must come from an `MPV_EVENT_PROPERTY_CHANGE` event that is still valid.
    unsafe fn read(prop: &libmpv2_sys::mpv_event_property) -> Self {
        use libmpv2_sys as sys;
        unsafe {
            match prop.format {
                sys::mpv_format_MPV_FORMAT_STRING => {
                    let p = *(prop.data as *const *const std::ffi::c_char);
                    Self::Str(CStr::from_ptr(p).to_string_lossy().into_owned())
                }
                sys::mpv_format_MPV_FORMAT_FLAG => Self::Flag(*(prop.data as *const i32) != 0),
                sys::mpv_format_MPV_FORMAT_INT64 => Self::Int64(*(prop.data as *const i64)),
                sys::mpv_format_MPV_FORMAT_DOUBLE => Self::Double(*(prop.data as *const f64)),
                _ => Self::None,
            }
        }
    }
}

use crate::log;
use crate::settings::ShotFormat;
use crate::tracks::{Track, TrackKind};

type GetProcAddress = Arc<dyn Fn(&std::ffi::CStr) -> *const c_void + Send + Sync>;

fn get_proc_address(gpa: &GetProcAddress, name: &str) -> *mut c_void {
    let name = CString::new(name).unwrap();
    gpa(&name) as *mut c_void
}

struct Target {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    width: i32,
    height: i32,
}

struct GlState {
    render: Option<RenderContext<'static>>,
    target: Option<Target>,
}

/// The render context is only ever touched from eframe's paint callbacks and
/// `on_exit`, which all run on the GL (main) thread.
struct GlCell(Mutex<GlState>);
unsafe impl Send for GlCell {}
unsafe impl Sync for GlCell {}

pub struct Player {
    mpv: &'static Mpv,
    gl: Arc<GlCell>,
    pub file: Option<PathBuf>,
    file_entry: Option<i64>,
    active_entry: Option<i64>,
    loaded_file: Option<PathBuf>,
    load_error: Option<String>,
    pub time: f64,
    pub duration: f64,
    pub paused: bool,
    pub tracks: Vec<Track>,
    pub aid: Option<i64>,
    pub sid: Option<i64>,
    pub video_height: Option<u32>,
    pub video_width: Option<u32>,
    pub video_codec: Option<String>,
    /// Frames per second of the video (container value, falling back to 23.976).
    pub fps: f64,
    /// The file is a single still picture (PNG, JPEG, …) rather than a video. Animated
    /// images (GIF, APNG, animated WebP) are videos.
    pub image: bool,
    /// mpv has finished opening `file` (its tracks, size and `image` are known).
    pub loaded: bool,
    /// (start time, title)
    pub chapters: Vec<(f64, String)>,
    /// A seek has been sent and mpv hasn't shown the resulting frame yet.
    seek_in_flight: Option<Instant>,
    /// mpv has shown a frame of the current file (a PLAYBACK_RESTART after its FILE_LOADED).
    frame_ready: bool,
    /// Newest seek requested while one was in flight; older ones are dropped.
    pending_seek: Option<(f64, bool)>,
    /// Last position delivered by mpv, including while a seek target is displayed.
    reported_time: Option<f64>,
    /// (path, mpv track id) of the subtitle file loaded from edited cues, if showing one.
    edited_sub: Option<(PathBuf, i64)>,
    /// `sid` to restore once the edited-subtitle track is removed.
    sid_before_edit: Option<Option<i64>>,
}

/// Property observation ids.
const OBSERVED: &[(&str, Format)] = &[
    ("time-pos", Format::Double),
    ("duration", Format::Double),
    ("pause", Format::Flag),
    ("aid", Format::String),
    ("sid", Format::String),
    ("width", Format::Int64),
    ("height", Format::Int64),
    ("track-list/count", Format::Int64),
    ("hwdec-current", Format::String),
];

// Keep screenshots CPU-readable without probing Vulkan Video. On NVIDIA,
// vulkan-copy has hung inside av_hwframe_transfer_data during backward seeks.
// mpv tries these in order and falls back to software if none is supported.
const HWDEC_COPY: &str = "nvdec-copy,vaapi-copy,videotoolbox-copy,d3d11va-copy,dxva2-copy";

fn hwdec_mode(enabled: bool) -> &'static str {
    if enabled { HWDEC_COPY } else { "no" }
}

/// Give up waiting for a seek to finish after this long (e.g. seek past the end).
const SEEK_TIMEOUT: Duration = Duration::from_millis(400);

impl Player {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        settings: &crate::settings::Settings,
    ) -> Result<Self> {
        let gpa = cc
            .get_proc_address
            .clone()
            .context("eframe did not provide an OpenGL context")?;

        let mut mpv = Mpv::with_initializer(|init| {
            init.set_option("vo", "libmpv")?;
            init.set_option("config", "no")?;
            init.set_option("terminal", "no")?;
            init.set_option("input-default-bindings", "no")?;
            // Screenshots need CPU-readable frames, including with CUDA/NVDEC.
            init.set_option("hwdec", hwdec_mode(settings.hwdec))?;
            init.set_option("keep-open", "yes")?;
            // A still image stays on screen instead of "playing" for a second.
            init.set_option("image-display-duration", "inf")?;
            init.set_option("idle", "yes")?;
            init.set_option("hr-seek", "yes")?;
            init.set_option("audio-display", "no")?;
            init.set_option("osd-level", "0")?;
            init.set_option("alang", settings.audio_langs.as_str())?;
            init.set_option("slang", settings.sub_langs.as_str())?;
            init.set_option("sub-auto", "fuzzy")?;
            // Keep recently decoded packets so scrubbing backwards doesn't re-read the file.
            init.set_option("demuxer-max-back-bytes", "150MiB")?;
            // Don't let mpv_render_context_render block the UI thread waiting for vsync timing.
            init.set_option("video-timing-offset", "0")?;
            init.set_option("screenshot-high-bit-depth", "no")?;
            init.set_option("screenshot-jpeg-quality", "95")?;
            init.set_option("screenshot-webp-quality", "92")?;
            Ok(())
        })
        .map_err(|e| anyhow!("failed to start libmpv: {e}"))?;

        let ctx = cc.egui_ctx.clone();
        mpv.set_wakeup_callback(move || ctx.request_repaint());

        // The player lives for the whole process; leaking gives the render context its 'static borrow.
        let mpv: &'static Mpv = Box::leak(Box::new(mpv));
        // libmpv2 doesn't wrap this call; route mpv's warnings into our log.
        unsafe {
            libmpv2_sys::mpv_request_log_messages(mpv.ctx.as_ptr(), c"warn".as_ptr());
        }
        // State arrives as events instead of being polled every frame: a synchronous
        // get_property has to wait for mpv's core, which stalls the UI while it decodes.
        for (i, (name, format)) in OBSERVED.iter().enumerate() {
            mpv.observe_property(name, *format, i as u64)
                .map_err(|e| anyhow!("observe {name}: {e}"))?;
        }

        let mut render = mpv
            .create_render_context([
                RenderParam::ApiType(RenderParamApiType::OpenGl),
                RenderParam::InitParams(OpenGLInitParams {
                    get_proc_address,
                    ctx: gpa,
                }),
            ])
            .map_err(|e| anyhow!("failed to create mpv render context: {e}"))?;
        let ctx = cc.egui_ctx.clone();
        render.set_update_callback(move || ctx.request_repaint());

        Ok(Self::with_handles(mpv, Some(render)))
    }

    fn with_handles(mpv: &'static Mpv, render: Option<RenderContext<'static>>) -> Self {
        Self {
            mpv,
            gl: Arc::new(GlCell(Mutex::new(GlState {
                render,
                target: None,
            }))),
            file: None,
            file_entry: None,
            active_entry: None,
            loaded_file: None,
            load_error: None,
            time: 0.0,
            duration: 0.0,
            paused: true,
            tracks: Vec::new(),
            aid: None,
            sid: None,
            video_height: None,
            video_width: None,
            video_codec: None,
            fps: 24000.0 / 1001.0,
            image: false,
            loaded: false,
            chapters: Vec::new(),
            seek_in_flight: None,
            frame_ready: false,
            pending_seek: None,
            reported_time: None,
            edited_sub: None,
            sid_before_edit: None,
        }
    }

    /// Run an mpv command without waiting for mpv's core.
    fn command_async(&self, args: &[&str]) {
        let cstrs: Vec<CString> = match args.iter().map(|a| CString::new(*a)).collect() {
            Ok(v) => v,
            Err(_) => return,
        };
        let mut ptrs: Vec<*const std::ffi::c_char> = cstrs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let err =
            unsafe { libmpv2_sys::mpv_command_async(self.mpv.ctx.as_ptr(), 0, ptrs.as_mut_ptr()) };
        if err < 0 {
            log::warn("mpv", format!("command {args:?} failed: {err}"));
        }
    }

    pub fn load(&mut self, path: &Path) -> Result<()> {
        let s = path.to_str().context("path is not valid UTF-8")?;
        self.mpv
            .command("loadfile", &[s])
            .map_err(|e| anyhow!("mpv could not open file: {e}"))?;
        log::info("player", format!("opening {}", path.display()));
        self.file = Some(path.to_path_buf());
        self.file_entry = self.mpv.get_property::<i64>("playlist/0/id").ok();
        self.loaded_file = None;
        self.load_error = None;
        self.tracks.clear();
        self.chapters.clear();
        self.seek_in_flight = None;
        self.pending_seek = None;
        self.reported_time = None;
        self.frame_ready = false;
        // Everything below describes the previous file. mpv reports the new values
        // as property changes / FILE_LOADED; until then nothing must build on the
        // old ones (e.g. thumbnails sized for the old aspect ratio and frame rate).
        self.time = 0.0;
        self.duration = 0.0;
        self.video_width = None;
        self.video_height = None;
        self.video_codec = None;
        self.fps = 24000.0 / 1001.0;
        self.image = false;
        self.loaded = false;
        // Track ids are per-file; whatever we'd loaded no longer applies.
        self.edited_sub = None;
        self.sid_before_edit = None;
        self.set_pause(true);
        Ok(())
    }

    /// Load `path` as an extra subtitle track and select it — for sidecar files the
    /// user points at explicitly, since `sub-auto` only catches same-named ones.
    pub fn add_sub(&mut self, path: &Path) -> Result<()> {
        let s = path.to_str().context("path is not valid UTF-8")?;
        self.mpv
            .command("sub-add", &[s, "select"])
            .map_err(|e| anyhow!("mpv could not load subtitle: {e}"))?;
        log::info(
            "player",
            format!("loaded external subtitle {}", path.display()),
        );
        Ok(())
    }

    pub fn close(&mut self) {
        self.command_async(&["stop"]);
        self.file = None;
        self.file_entry = None;
        self.active_entry = None;
        self.loaded_file = None;
        self.load_error = None;
        self.tracks.clear();
        self.chapters.clear();
        self.time = 0.0;
        self.duration = 0.0;
        self.seek_in_flight = None;
        self.pending_seek = None;
        self.reported_time = None;
        self.frame_ready = false;
        self.aid = None;
        self.sid = None;
        self.video_height = None;
        self.video_width = None;
        self.video_codec = None;
        self.image = false;
        self.loaded = false;
        self.edited_sub = None;
        self.sid_before_edit = None;
    }

    pub fn take_loaded_file(&mut self) -> Option<PathBuf> {
        self.loaded_file.take()
    }

    pub fn take_load_error(&mut self) -> Option<String> {
        self.load_error.take()
    }

    /// Apply mpv's queued events. Call once per UI frame.
    pub fn poll(&mut self) {
        use libmpv2_sys as sys;
        let mut file_loaded = false;
        let mut load_error = None;
        let mut reload_tracks = false;
        loop {
            // Read events through the C API: libmpv2's wrapper reports "property became
            // unavailable" the same way as "queue empty".
            let ev = unsafe { &*sys::mpv_wait_event(self.mpv.ctx.as_ptr(), 0.0) };
            match ev.event_id {
                sys::mpv_event_id_MPV_EVENT_NONE => break,
                sys::mpv_event_id_MPV_EVENT_PROPERTY_CHANGE => {
                    let prop = unsafe { &*(ev.data as *const sys::mpv_event_property) };
                    let name = unsafe { CStr::from_ptr(prop.name) }.to_str().unwrap_or("");
                    let value = unsafe { PropValue::read(prop) };
                    match (name, value) {
                        ("time-pos", PropValue::Double(v)) => self.reported_time = Some(v),
                        ("duration", PropValue::Double(v)) => self.duration = v,
                        ("pause", PropValue::Flag(b)) => self.paused = b,
                        ("aid", PropValue::Str(s)) => self.aid = s.parse().ok(),
                        ("sid", PropValue::Str(s)) => {
                            let new = s.parse().ok();
                            // Don't let mpv's report of switching to our own injected
                            // edited-subtitle track look like the user picked a new one.
                            let is_edit_track = self
                                .edited_sub
                                .as_ref()
                                .is_some_and(|(_, id)| Some(*id) == new);
                            if !is_edit_track {
                                self.sid = new;
                            }
                        }
                        ("width", PropValue::Int64(v)) => self.video_width = Some(v as u32),
                        ("height", PropValue::Int64(v)) => self.video_height = Some(v as u32),
                        ("track-list/count", _) => reload_tracks = true,
                        ("hwdec-current", PropValue::Str(s)) => {
                            log::info("mpv", format!("hardware decoder: {s}"));
                        }
                        _ => {}
                    }
                }
                sys::mpv_event_id_MPV_EVENT_PLAYBACK_RESTART => {
                    // Never query the core here: it may already be decoding the
                    // next seek, and this is also the thread that renders video.
                    // Drain old events before dispatching the next queued target.
                    self.seek_in_flight = None;
                    // A restart queued before this file's FILE_LOADED belongs to the previous one.
                    if self.loaded || file_loaded {
                        self.frame_ready = true;
                    }
                }
                sys::mpv_event_id_MPV_EVENT_START_FILE => {
                    let start = unsafe { &*(ev.data as *const sys::mpv_event_start_file) };
                    self.active_entry = Some(start.playlist_entry_id);
                }
                sys::mpv_event_id_MPV_EVENT_FILE_LOADED => {
                    file_loaded = self.file.is_some()
                        && self
                            .file_entry
                            .is_none_or(|id| Some(id) == self.active_entry);
                }
                sys::mpv_event_id_MPV_EVENT_END_FILE => {
                    let end = unsafe { &*(ev.data as *const sys::mpv_event_end_file) };
                    if end.reason == sys::mpv_end_file_reason_MPV_END_FILE_REASON_ERROR
                        && self.file.is_some()
                        && self.file_entry.is_none_or(|id| id == end.playlist_entry_id)
                    {
                        let reason = unsafe { CStr::from_ptr(sys::mpv_error_string(end.error)) };
                        load_error = Some(format!(
                            "Could not open {}: {}",
                            self.file
                                .as_deref()
                                .unwrap_or_else(|| Path::new("video"))
                                .display(),
                            reason.to_string_lossy()
                        ));
                    }
                }
                sys::mpv_event_id_MPV_EVENT_LOG_MESSAGE => {
                    let m = unsafe { &*(ev.data as *const sys::mpv_event_log_message) };
                    let text = |p| unsafe { CStr::from_ptr(p) }.to_string_lossy();
                    let lvl = match text(m.level).as_ref() {
                        "fatal" | "error" => log::Level::Error,
                        "warn" => log::Level::Warn,
                        _ => log::Level::Debug,
                    };
                    log::log(
                        lvl,
                        "mpv",
                        format!("[{}] {}", text(m.prefix), text(m.text).trim_end()),
                    );
                }
                _ => {}
            }
        }

        if let Some(error) = load_error {
            self.close();
            self.load_error = Some(error);
            return;
        }

        if self
            .seek_in_flight
            .is_some_and(|t| t.elapsed() > SEEK_TIMEOUT)
        {
            self.seek_in_flight = None;
        }
        if self.seek_in_flight.is_none()
            && let Some(t) = self.reported_time
        {
            self.time = t;
        }
        if reload_tracks || file_loaded {
            self.tracks = self.read_tracks();
            // Hide our own injected edited-subtitle track from the rest of the app —
            // it's an implementation detail, not something the user picked.
            if let Some((_, id)) = &self.edited_sub {
                self.tracks
                    .retain(|t| !(t.kind == TrackKind::Sub && t.id == *id));
            }
        }
        if file_loaded {
            if !self
                .tracks
                .iter()
                .any(|track| track.kind == TrackKind::Video)
            {
                let path = self.file.clone().unwrap_or_default();
                self.close();
                self.load_error = Some(format!("No video track found in {}", path.display()));
                return;
            }
            self.on_file_loaded();
            self.loaded_file = self.file.clone();
        }
        if self.seek_in_flight.is_none()
            && let Some((t, exact)) = self.pending_seek.take()
        {
            self.send_seek(t, exact);
        }
    }

    fn on_file_loaded(&mut self) {
        self.fps = self
            .mpv
            .get_property::<f64>("container-fps")
            .ok()
            .filter(|f| *f > 1.0 && *f < 500.0)
            .unwrap_or(24000.0 / 1001.0);
        self.video_codec = self.mpv.get_property::<String>("video-codec").ok();
        // Cover art next to an audio track is also an "image"; that file is music, not a picture.
        self.image = self
            .mpv
            .get_property::<bool>("current-tracks/video/image")
            .unwrap_or(false)
            && !self.tracks.iter().any(|t| t.kind == TrackKind::Audio);
        self.loaded = true;
        let n = self
            .mpv
            .get_property::<i64>("chapter-list/count")
            .unwrap_or(0);
        self.chapters = (0..n)
            .filter_map(|i| {
                let t = self
                    .mpv
                    .get_property::<f64>(&format!("chapter-list/{i}/time"))
                    .ok()?;
                let title = self
                    .mpv
                    .get_property::<String>(&format!("chapter-list/{i}/title"))
                    .unwrap_or_else(|_| format!("Chapter {}", i + 1));
                Some((t, title))
            })
            .collect();
        log::info(
            "player",
            format!(
                "loaded: {} {}, {} tracks, {} chapters",
                self.video_codec.as_deref().unwrap_or("?"),
                if self.image {
                    "(still)".to_owned()
                } else {
                    format!("@ {:.3} fps", self.fps)
                },
                self.tracks.len(),
                self.chapters.len()
            ),
        );
    }

    /// Start/end of the subtitle line currently on screen.
    pub fn current_sub_line(&self) -> Option<(f64, f64)> {
        let start = self.mpv.get_property::<f64>("sub-start").ok()?;
        let end = self.mpv.get_property::<f64>("sub-end").ok()?;
        (end > start).then_some((start, end))
    }

    /// Jump to the previous/next subtitle line.
    pub fn sub_seek(&mut self, forward: bool) {
        self.command_async(&["sub-seek", if forward { "1" } else { "-1" }]);
    }

    pub fn set_hwdec(&self, on: bool) {
        self.command_async(&["set", "hwdec", hwdec_mode(on)]);
    }

    pub fn set_langs(&self, audio: &str, sub: &str) {
        let _ = self.mpv.set_property("alang", audio);
        let _ = self.mpv.set_property("slang", sub);
    }

    fn read_tracks(&self) -> Vec<Track> {
        let count = self
            .mpv
            .get_property::<i64>("track-list/count")
            .unwrap_or(0);
        let s = |i: i64, k: &str| {
            self.mpv
                .get_property::<String>(&format!("track-list/{i}/{k}"))
                .ok()
                .filter(|v| !v.is_empty())
        };
        let n = |i: i64, k: &str| {
            self.mpv
                .get_property::<i64>(&format!("track-list/{i}/{k}"))
                .ok()
        };

        (0..count)
            .filter_map(|i| {
                let kind = match s(i, "type")?.as_str() {
                    "video" => TrackKind::Video,
                    "audio" => TrackKind::Audio,
                    "sub" => TrackKind::Sub,
                    _ => return None,
                };
                let external = self
                    .mpv
                    .get_property::<bool>(&format!("track-list/{i}/external"))
                    .unwrap_or(false);
                Some(Track {
                    kind,
                    id: n(i, "id")?,
                    ff_index: n(i, "ff-index"),
                    lang: s(i, "lang"),
                    title: s(i, "title"),
                    codec: s(i, "codec").unwrap_or_else(|| "?".into()),
                    external: external
                        .then(|| s(i, "external-filename").map(PathBuf::from))
                        .flatten(),
                    channels: n(i, "demux-channel-count"),
                })
            })
            .collect()
    }

    pub fn current(&self, kind: TrackKind) -> Option<&Track> {
        let id = match kind {
            TrackKind::Audio => self.aid?,
            TrackKind::Sub => self.sid?,
            TrackKind::Video => return self.tracks.iter().find(|t| t.kind == kind),
        };
        self.tracks.iter().find(|t| t.kind == kind && t.id == id)
    }

    /// Synchronous MCP selection updates the cached ID before another command
    /// in the same GUI frame can snapshot subtitles/audio for an export.
    pub fn select_track_checked(&mut self, kind: TrackKind, id: Option<i64>) -> Result<()> {
        if kind == TrackKind::Sub {
            self.hide_edited_subs();
        }
        let property = match kind {
            TrackKind::Audio => "aid",
            TrackKind::Sub => "sid",
            TrackKind::Video => "vid",
        };
        let value = id.map(|id| id.to_string()).unwrap_or_else(|| "no".into());
        self.mpv
            .set_property(property, value.as_str())
            .map_err(|e| anyhow!("Could not select media track: {e}"))?;
        match kind {
            TrackKind::Audio => self.aid = id,
            TrackKind::Sub => self.sid = id,
            TrackKind::Video => {}
        }
        Ok(())
    }
    pub fn add_sub_checked(&mut self, path: &Path) -> Result<()> {
        self.hide_edited_subs();
        self.add_sub(path)?;
        self.tracks = self.read_tracks();
        self.sid = self
            .mpv
            .get_property::<String>("sid")
            .ok()
            .and_then(|v| v.parse().ok());
        Ok(())
    }
    pub fn select_track(&self, kind: TrackKind, id: Option<i64>) {
        let prop = match kind {
            TrackKind::Audio => "aid",
            TrackKind::Sub => "sid",
            TrackKind::Video => "vid",
        };
        let value = id.map_or_else(|| "no".to_string(), |id| id.to_string());
        let _ = self.mpv.set_property(prop, value.as_str());
    }

    /// Show `path` as the active subtitle track in place of whatever mpv was rendering
    /// natively — used once cues are edited, so the preview renders the edit through
    /// mpv itself rather than drawing a lookalike over it. Safe to call repeatedly after
    /// rewriting the same file (e.g. after every further edit): reloads it in place
    /// instead of piling up duplicate tracks.
    pub fn show_edited_subs(&mut self, path: &Path) {
        let Some(s) = path.to_str() else { return };
        match &self.edited_sub {
            Some((p, id)) if p == path => {
                let id = id.to_string();
                self.command_async(&["sub-reload", &id]);
                return;
            }
            Some((_, id)) => {
                let _ = self.mpv.command("sub-remove", &[&id.to_string()]);
                self.edited_sub = None;
            }
            None => {}
        }
        if self.sid_before_edit.is_none() {
            self.sid_before_edit = Some(self.sid);
        }
        if self.mpv.command("sub-add", &[s, "select"]).is_ok()
            && let Ok(id) = self.mpv.get_property::<i64>("sid")
        {
            // `self.sid` deliberately keeps pointing at the track the user actually
            // selected (see the `poll()` filter above) — mpv itself still renders `id`.
            self.edited_sub = Some((path.to_path_buf(), id));
        }
    }

    /// Remove the edited-subtitle track, if any, and restore whatever was selected before.
    pub fn hide_edited_subs(&mut self) {
        if let Some((_, id)) = self.edited_sub.take() {
            let _ = self.mpv.command("sub-remove", &[&id.to_string()]);
        }
        if let Some(prev) = self.sid_before_edit.take() {
            self.select_track(TrackKind::Sub, prev);
        }
    }

    pub fn set_pause(&self, pause: bool) {
        self.command_async(&["set", "pause", if pause { "yes" } else { "no" }]);
    }

    pub fn toggle_pause(&self) {
        self.command_async(&["cycle", "pause"]);
    }

    /// Seek to `t`. While scrubbing, only one seek is outstanding at a time and only
    /// the newest target is kept, so mpv never builds up a backlog.
    /// `exact = false` lands on the nearest keyframe, which is much faster.
    pub fn seek(&mut self, t: f64, exact: bool) {
        let t = t.clamp(0.0, self.duration.max(0.0));
        if self.seek_in_flight.is_some() {
            // A precise request must not be downgraded by a later fast one for the same spot.
            let exact = exact
                || self
                    .pending_seek
                    .is_some_and(|(target, precise)| target == t && precise);
            self.pending_seek = Some((t, exact));
            return;
        }
        self.send_seek(t, exact);
    }

    fn send_seek(&mut self, t: f64, exact: bool) {
        let mode = if exact {
            "absolute+exact"
        } else {
            "absolute+keyframes"
        };
        self.command_async(&["seek", &format!("{t:.4}"), mode]);
        // Show the target immediately; mpv's time-pos follows when the frame is ready.
        self.time = t;
        self.seek_in_flight = Some(Instant::now());
    }

    /// The file's first frame is up and no seek is outstanding, so the frame on screen is the
    /// one at `time`. Right after `load` or `seek`, `file` and `time` already name the target
    /// while mpv still shows the previous frame.
    pub fn settled(&self) -> bool {
        self.loaded
            && self.frame_ready
            && self.seek_in_flight.is_none()
            && self.pending_seek.is_none()
    }

    pub fn seek_relative(&mut self, delta: f64) {
        self.pending_seek = None;
        self.reported_time = None;
        self.command_async(&["seek", &format!("{delta:.4}"), "relative+exact"]);
    }

    /// Step `n` frames (negative = backwards). One frame uses mpv's frame stepping;
    /// more is an exact seek to the target frame.
    pub fn step_frames(&mut self, n: i64) {
        match n {
            1 | -1 => {
                self.pending_seek = None;
                self.reported_time = None;
                self.command_async(&[if n == 1 {
                    "frame-step"
                } else {
                    "frame-back-step"
                }]);
            }
            0 => {}
            _ => {
                let frame = (self.time * self.fps).round() + n as f64;
                self.seek(frame.max(0.0) / self.fps, true);
            }
        }
    }

    pub fn set_volume(&self, volume: f64) {
        let _ = self.mpv.set_property("volume", volume);
    }

    /// Playback speed multiplier (1.0 = normal).
    pub fn set_speed(&self, speed: f64) {
        let _ = self.mpv.set_property("speed", speed);
    }

    pub fn set_mute(&self, mute: bool) {
        let _ = self.mpv.set_property("mute", mute);
    }

    /// Show or hide subtitles in the preview (doesn't change the selected track).
    pub fn set_sub_visibility(&self, visible: bool) {
        let _ = self.mpv.set_property("sub-visibility", visible);
    }

    /// Preview framing: `zoom` is log2 relative to fit-to-window, `panscan` 1.0 crops to
    /// fill, `pan` is in fractions of the displayed video, `aspect` e.g. "16:9" or "no" (from the file).
    pub fn set_view(&self, zoom: f64, panscan: f64, pan: (f64, f64), aspect: &str) {
        let _ = self.mpv.set_property("video-zoom", zoom);
        let _ = self.mpv.set_property("panscan", panscan);
        let _ = self.mpv.set_property("video-pan-x", pan.0);
        let _ = self.mpv.set_property("video-pan-y", pan.1);
        let _ = self.mpv.set_property("video-aspect-override", aspect);
    }

    /// Loop playback between a and b (both `None` disables the loop).
    pub fn set_ab_loop(&self, ab: Option<(f64, f64)>) {
        match ab {
            Some((a, b)) => {
                let _ = self.mpv.set_property("ab-loop-a", a);
                let _ = self.mpv.set_property("ab-loop-b", b);
            }
            None => {
                let _ = self.mpv.set_property("ab-loop-a", "no");
                let _ = self.mpv.set_property("ab-loop-b", "no");
            }
        }
    }

    /// Save the current frame at source resolution, exactly as mpv renders it.
    pub fn screenshot(&self, path: &Path, format: ShotFormat, with_subs: bool) -> Result<()> {
        let s = path.to_str().context("path is not valid UTF-8")?;
        self.mpv
            .set_property("screenshot-format", format.ext())
            .map_err(|e| anyhow!("{e}"))?;
        // "Burn in" must include subtitles even when they're hidden in the preview.
        let hidden = with_subs
            && !self
                .mpv
                .get_property::<bool>("sub-visibility")
                .unwrap_or(true);
        if hidden {
            self.set_sub_visibility(true);
        }
        let result = self
            .mpv
            .command(
                "screenshot-to-file",
                &[s, if with_subs { "subtitles" } else { "video" }],
            )
            .map_err(|e| anyhow!("screenshot failed: {e}"));
        if hidden {
            self.set_sub_visibility(false);
        }
        result
    }

    /// Draw the video into `rect`.
    pub fn paint(&self, ui: &egui::Ui, rect: egui::Rect) {
        let gl = self.gl.clone();
        let callback = egui_glow::CallbackFn::new(move |info, painter| {
            gl.paint(&info, painter);
        });
        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(callback),
        });
    }

    /// Free GL resources while the context is still alive.
    pub fn destroy_gl(&self, gl: Option<&glow::Context>) {
        let mut state = self.gl.0.lock().unwrap();
        state.render = None;
        if let (Some(gl), Some(t)) = (gl, state.target.take()) {
            unsafe {
                gl.delete_framebuffer(t.fbo);
                gl.delete_texture(t.tex);
            }
        }
    }
}

impl GlCell {
    fn paint(&self, info: &egui::PaintCallbackInfo, painter: &egui_glow::Painter) {
        let gl = painter.gl();
        let vp = info.viewport_in_pixels();
        if vp.width_px <= 0 || vp.height_px <= 0 {
            return;
        }
        let mut state = self.0.lock().unwrap();
        let GlState { render, target } = &mut *state;
        let Some(render) = render.as_ref() else {
            return;
        };

        unsafe {
            if target
                .as_ref()
                .is_none_or(|t| t.width != vp.width_px || t.height != vp.height_px)
            {
                if let Some(old) = target.take() {
                    gl.delete_framebuffer(old.fbo);
                    gl.delete_texture(old.tex);
                }
                match create_target(gl, vp.width_px, vp.height_px) {
                    Ok(t) => *target = Some(t),
                    Err(e) => {
                        eprintln!("video target: {e}");
                        return;
                    }
                }
            }
            let t = target.as_ref().unwrap();

            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            let fbo_id = t.fbo.0.get() as i32;
            if let Err(e) = render.render::<GetProcAddress>(fbo_id, t.width, t.height, true) {
                eprintln!("mpv render: {e}");
            }

            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(t.fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, painter.intermediate_fbo());
            gl.blit_framebuffer(
                0,
                0,
                t.width,
                t.height,
                vp.left_px,
                vp.from_bottom_px,
                vp.left_px + t.width,
                vp.from_bottom_px + t.height,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());
        }
    }
}

unsafe fn create_target(gl: &glow::Context, width: i32, height: i32) -> Result<Target, String> {
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.bind_texture(glow::TEXTURE_2D, None);

        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(tex),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            return Err(format!("framebuffer incomplete: {status:#x}"));
        }
        Ok(Target {
            fbo,
            tex,
            width,
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_player() -> Player {
        let mpv = Mpv::with_initializer(|init| {
            init.set_option("vo", "null")?;
            init.set_option("ao", "null")?;
            init.set_option("config", "no")?;
            init.set_option("terminal", "no")?;
            init.set_option("idle", "yes")?;
            Ok(())
        })
        .unwrap();
        Player::with_handles(Box::leak(Box::new(mpv)), None)
    }

    #[test]
    fn newer_seek_actions_preserve_precision_and_supersede_pending_targets() {
        let mut player = test_player();
        player.duration = 100.0;
        player.seek_in_flight = Some(Instant::now());
        player.seek(20.0, true);
        player.seek(20.0, false);
        assert_eq!(player.pending_seek, Some((20.0, true)));
        player.seek(30.0, false);
        assert_eq!(player.pending_seek, Some((30.0, false)));
        player.seek_relative(2.0);
        assert!(player.pending_seek.is_none());
        for step in [1, -1] {
            player.seek(20.0, true);
            player.step_frames(step);
            assert!(player.pending_seek.is_none());
        }
    }

    #[test]
    fn failed_load_reports_error_instead_of_loaded_file() {
        let root = crate::export::Scratch::new(&std::env::temp_dir(), 0).unwrap();
        let path = root.path.join("corrupt.mkv");
        std::fs::write(&path, "not a video").unwrap();
        let mut player = test_player();
        player.load(&path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let error = loop {
            player.poll();
            assert!(player.take_loaded_file().is_none());
            if let Some(error) = player.take_load_error() {
                break error;
            }
            assert!(Instant::now() < deadline, "missing load failure");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(error.contains("corrupt.mkv"), "{error}");
        assert!(player.file.is_none());
        assert!(player.pending_seek.is_none());
    }

    #[test]
    fn settled_after_load_means_the_new_files_frame_is_up() {
        let root = crate::export::Scratch::new(&std::env::temp_dir(), 0).unwrap();
        let clip = |name: &str, color: &str| {
            let path = root.path.join(name);
            let output = std::process::Command::new(crate::export::find_tool("ffmpeg"))
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg(format!("color=c={color}:s=64x64:r=10:d=2"))
                .args(["-c:v", "ffv1"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(output.status.success());
            path
        };
        let (red, blue) = (clip("red.mkv", "red"), clip("blue.mkv", "blue"));
        let mut player = test_player();
        let settle = |player: &mut Player| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !player.settled() {
                assert!(Instant::now() < deadline, "never settled");
                std::thread::sleep(Duration::from_millis(5));
                player.poll();
            }
        };
        player.load(&red).unwrap();
        settle(&mut player);
        player.seek(1.0, true);
        assert!(!player.settled(), "a seek is outstanding");
        player.load(&blue).unwrap();
        assert!(!player.settled(), "the new file isn't up yet");
        player.poll();
        settle(&mut player);
        let shot = root.path.join("shot.png");
        player.screenshot(&shot, ShotFormat::Png, false).unwrap();
        let px = image::open(&shot).unwrap().to_rgb8().get_pixel(32, 32).0;
        assert!(
            px[2] > 200 && px[0] < 50,
            "expected the blue file, got {px:?}"
        );
        // Images settle too, or nothing waiting on them would ever start.
        let green = root.path.join("green.png");
        image::RgbImage::from_pixel(64, 64, image::Rgb([0, 255, 0]))
            .save(&green)
            .unwrap();
        player.load(&green).unwrap();
        settle(&mut player);
        player.screenshot(&shot, ShotFormat::Png, false).unwrap();
        let px = image::open(&shot).unwrap().to_rgb8().get_pixel(32, 32).0;
        assert!(px[1] > 200 && px[0] < 50, "expected the image, got {px:?}");
        player.close();
        assert!(!player.settled());
    }

    #[test]
    fn successful_load_is_reported_only_after_file_loaded() {
        let root = crate::export::Scratch::new(&std::env::temp_dir(), 0).unwrap();
        let path = root.path.join("video.mkv");
        let output = std::process::Command::new(crate::export::find_tool("ffmpeg"))
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=16x16:r=1:d=1",
                "-c:v",
                "ffv1",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut player = test_player();
        let broken = root.path.join("earlier-corrupt.mkv");
        std::fs::write(&broken, "not a video").unwrap();
        player.load(&broken).unwrap();
        // Leave its failure in mpv's event queue, then replace it before polling.
        std::thread::sleep(Duration::from_millis(50));
        player.load(&path).unwrap();
        assert!(player.file_entry.is_some());
        assert!(player.take_loaded_file().is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            player.poll();
            assert!(player.take_load_error().is_none());
            if let Some(loaded) = player.take_loaded_file() {
                assert_eq!(loaded, path);
                break;
            }
            assert!(Instant::now() < deadline, "missing FILE_LOADED");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(player.take_loaded_file().is_none());
        player.close();
    }

    /// Exercise the real decoder and Player event/seek queue without a GUI.
    /// Run under an external timeout to catch decoder/driver hangs as well.
    #[test]
    #[ignore = "requires WEEBSHOT_SAMPLE; set WEEBSHOT_EXPECT_HWDEC to require a GPU backend"]
    fn backward_scrubbing_and_screenshot() {
        let sample =
            PathBuf::from(std::env::var_os("WEEBSHOT_SAMPLE").expect("set WEEBSHOT_SAMPLE"));
        let mpv = Mpv::with_initializer(|init| {
            init.set_option("vo", "null")?;
            init.set_option("ao", "null")?;
            init.set_option("config", "no")?;
            init.set_option("pause", "yes")?;
            init.set_option("keep-open", "yes")?;
            init.set_option("hwdec", hwdec_mode(true))?;
            Ok(())
        })
        .unwrap();
        for (i, (name, format)) in OBSERVED.iter().enumerate() {
            mpv.observe_property(name, *format, i as u64).unwrap();
        }
        let mut player = Player::with_handles(Box::leak(Box::new(mpv)), None);
        player.load(&sample).unwrap();

        let wait = |player: &mut Player, ready: &dyn Fn(&Player) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                player.poll();
                if ready(player) {
                    break;
                }
                assert!(Instant::now() < deadline, "timed out waiting for mpv");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        wait(&mut player, &|p| {
            p.duration > 0.0 && p.reported_time.is_some()
        });
        if let Ok(expected) = std::env::var("WEEBSHOT_EXPECT_HWDEC") {
            assert_eq!(
                player.mpv.get_property::<String>("hwdec-current").unwrap(),
                expected
            );
        }
        // Each burst replaces pending requests, ending with an exact backwards
        // target. Pause uses the same path as the frame stepping UI.
        for round in 0..30 {
            let end = 1.0 + (round % 10) as f64;
            player.seek(end + 15.0, true);
            for step in (0..20).rev() {
                player.seek(end + step as f64 * 0.5, false);
            }
            player.seek(end, true);
            player.set_pause(true);
            wait(&mut player, &|p| {
                p.seek_in_flight.is_none()
                    && p.pending_seek.is_none()
                    && p.reported_time.is_some_and(|t| (t - end).abs() < 0.1)
            });
        }
        // This is the source frame used by screenshot upscaling: it must remain
        // downloadable even with hardware decoding enabled.
        let dir = std::env::temp_dir().join(format!("weebshot-seek-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("frame.png");
        player.screenshot(&shot, ShotFormat::Png, false).unwrap();
        let image = image::open(&shot).unwrap();
        assert_eq!(Some(image.width()), player.video_width);
        assert_eq!(Some(image.height()), player.video_height);
        std::fs::remove_dir_all(dir).unwrap();
        player.close();
        assert!(player.seek_in_flight.is_none());
        assert!(player.pending_seek.is_none());
        let mpv = player.mpv as *const Mpv as *mut Mpv;
        drop(player);
        // No render context or references remain; stop decoder threads before
        // the test process unloads the GPU libraries.
        unsafe { drop(Box::from_raw(mpv)) };
    }
}
