//! Zoomable timeline with ruler, video lane (chapters), subtitle lane and In/Out markers.

use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, pos2, vec2};

use super::App;
use crate::fonts::icon;
use crate::keymap::Action;
use crate::subs::Cue;
use crate::theme::Palette;
use crate::thumbs::{THUMB_H, Thumbs};
use crate::util::{fmt_ruler, fmt_time};
use crate::waveform::Waveform;

const GUTTER: f32 = 58.0;
const RULER_H: f32 = 22.0;
const VIDEO_H: f32 = 58.0;
const SUBS_H: f32 = 26.0;
const AUDIO_H: f32 = 36.0;
const SCENES_H: f32 = 22.0;
/// Header row (zoom buttons, lane toggles) plus panel margins.
const HEADER_H: f32 = 34.0;

/// Panel height that fits the visible lanes exactly, with no empty space below them.
pub fn fitted_height(show_audio: bool, show_subs: bool, sub_rows: usize, show_scenes: bool) -> f32 {
    HEADER_H
        + RULER_H
        + VIDEO_H
        + if show_scenes { SCENES_H } else { 0.0 }
        + if show_audio { AUDIO_H } else { 0.0 }
        + if show_subs {
            SUBS_H * sub_rows as f32
        } else {
            0.0
        }
}

/// Subtitle lane row (0 or 1) for each `(start, end)` span, so lines on screen at the
/// same time (dialogue over a sign, two speakers) sit side by side in two rows instead
/// of on top of each other. A line goes to the first row unless that is still occupied.
/// With three or more at once, it shares the row that frees up first.
fn cue_rows(spans: impl Iterator<Item = (f64, f64)>) -> Vec<u8> {
    let spans: Vec<(f64, f64)> = spans.collect();
    // Retimed cues are not re-sorted, so don't rely on the slice order.
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(|&a, &b| spans[a].0.total_cmp(&spans[b].0));
    let mut rows = vec![0u8; spans.len()];
    let mut busy_until = [f64::NEG_INFINITY; 2];
    for i in order {
        let (start, end) = spans[i];
        let row = if start >= busy_until[0] {
            0
        } else if start >= busy_until[1] || busy_until[1] < busy_until[0] {
            1
        } else {
            0
        };
        busy_until[row] = busy_until[row].max(end);
        rows[i] = row as u8;
    }
    rows
}
/// Smallest visible span (seconds).
const MIN_SPAN: f64 = 0.4;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Scrub,
    In,
    Out,
    /// Moving the whole In→Out range; `grab` is the time under the pointer at the start.
    Range {
        grab: f64,
        a: f64,
        b: f64,
    },
    Pan {
        start_x: f32,
        start_view: f64,
    },
    /// Moving a subtitle cue (retiming); `grab` is the time under the pointer at the start.
    SubMove {
        idx: usize,
        grab: f64,
        a: f64,
        b: f64,
    },
    /// Resizing one edge of a subtitle cue.
    SubEdge {
        idx: usize,
        start_edge: bool,
    },
}

pub struct TimelineState {
    view_start: f64,
    /// `None` = fit the whole file.
    view_len: Option<f64>,
    drag: Option<Drag>,
    /// Position under the pointer while scrubbing.
    pub scrub: Option<f64>,
    /// Playhead position when a drag started (marker drags return to it).
    restore_time: Option<f64>,
    /// What the viewer is previewing while a marker (or the range) is dragged.
    pub marker_preview: Option<MarkerPreview>,
    /// Range and thumbnail spacing the filmstrip wants decoded: (start, end, spacing).
    pub thumb_request: Option<(f64, f64, f64)>,
    last_time: f64,
    /// A subtitle cue whose text is being edited in place: (index, buffer).
    editing_cue: Option<(usize, String)>,
    /// The subtitle cue clicked on, if any — sticky until another is clicked (or away),
    /// independent of the playhead, so playback moving past it doesn't change what
    /// `Action::DeleteSubtitleLine` would act on.
    pub selected_cue: Option<usize>,
    /// Rows the subtitle lane needed last frame (2 when lines overlap in time).
    sub_rows: usize,
}

impl Default for TimelineState {
    fn default() -> Self {
        Self {
            view_start: 0.0,
            view_len: None,
            drag: None,
            scrub: None,
            restore_time: None,
            marker_preview: None,
            thumb_request: None,
            last_time: 0.0,
            editing_cue: None,
            selected_cue: None,
            sub_rows: 1,
        }
    }
}

impl TimelineState {
    /// Rows the subtitle lane currently uses.
    pub fn sub_rows(&self) -> usize {
        self.sub_rows
    }

    pub fn fit(&mut self) {
        self.view_len = None;
        self.view_start = 0.0;
    }

    fn span(&self, duration: f64) -> f64 {
        self.view_len.unwrap_or(duration).max(MIN_SPAN)
    }

    /// Multiply the visible span by `factor`, keeping `anchor` (default: view center) in place.
    pub fn zoom(&mut self, factor: f64, anchor: Option<f64>, duration: f64) {
        let span = self.span(duration);
        let new = (span * factor).clamp(MIN_SPAN, duration.max(MIN_SPAN));
        let anchor = anchor.unwrap_or(self.view_start + span / 2.0);
        let rel = (anchor - self.view_start) / span;
        self.view_start = anchor - rel * new;
        self.view_len = (new < duration).then_some(new);
        self.clamp(duration);
    }

    pub(super) fn zoom_to(&mut self, a: f64, b: f64, duration: f64) {
        let pad = (b - a) * 0.1;
        self.view_len = Some((b - a + 2.0 * pad).max(MIN_SPAN));
        self.view_start = a - pad;
        self.clamp(duration);
    }

    /// Zoom as 0 (whole file) … 1 (most zoomed in), on a log scale.
    pub fn zoom_level(&self, duration: f64) -> f32 {
        if duration <= MIN_SPAN {
            return 0.0;
        }
        ((duration / self.span(duration)).ln() / (duration / MIN_SPAN).ln()) as f32
    }

    /// Set the zoom from a 0…1 level, keeping `anchor` (e.g. the playhead) in view.
    pub fn set_zoom_level(&mut self, level: f32, anchor: f64, duration: f64) {
        if duration <= MIN_SPAN {
            return;
        }
        let span = duration * (MIN_SPAN / duration).powf(level.clamp(0.0, 1.0) as f64);
        let factor = span / self.span(duration);
        let anchor = if (self.view_start..=self.view_start + self.span(duration)).contains(&anchor)
        {
            anchor
        } else {
            self.view_start + self.span(duration) / 2.0
        };
        self.zoom(factor, Some(anchor), duration);
    }

    fn clamp(&mut self, duration: f64) {
        let span = self.span(duration);
        self.view_start = self.view_start.clamp(0.0, (duration - span).max(0.0));
        if self.view_len.is_none() {
            self.view_start = 0.0;
        }
    }
}

/// A marker being dragged: the viewer shows its frame and labels it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MarkerPreview {
    In(f64),
    Out(f64),
    /// The whole range is moving: (in, out).
    Range(f64, f64),
}

impl TimelineState {
    /// Show a marker preview without an actual drag (docs screenshots).
    pub(super) fn fake_marker_drag(
        &mut self,
        preview: Option<MarkerPreview>,
        restore: Option<f64>,
    ) {
        self.marker_preview = preview;
        self.restore_time = restore;
    }

    /// The cue list was replaced (track switched): selection and any in-progress text
    /// edit refer to lines that no longer exist. An orphaned `editing_cue` would never
    /// be drawn again, and it gates all timeline interaction.
    pub(super) fn cues_replaced(&mut self) {
        self.selected_cue = None;
        self.editing_cue = None;
    }

    /// Cue `idx` was deleted: later indices shift down, and anything pointing at the
    /// deleted line itself no longer refers to anything.
    pub(super) fn cue_removed(&mut self, idx: usize) {
        let shift = |i: usize| match i {
            i if i == idx => None,
            i if i > idx => Some(i - 1),
            i => Some(i),
        };
        self.selected_cue = self.selected_cue.and_then(shift);
        self.editing_cue = self
            .editing_cue
            .take()
            .and_then(|(i, text)| shift(i).map(|i| (i, text)));
    }
}

/// How far a found scene got in a scan; colours its block.
#[derive(Clone, Copy, PartialEq)]
pub enum SceneState {
    Found,
    Pending,
    Passed,
    Failed,
}

/// A stitchable scene from "Find stitchable scenes", as a block in its lane.
pub struct SceneMark {
    pub index: usize,
    pub start: f64,
    pub end: f64,
    pub label: String,
    pub state: SceneState,
    pub texture: (egui::TextureId, egui::Vec2),
    pub selected: bool,
}

pub enum Event {
    StitchSelection,
    SelectScene(usize),
    MarkScene(usize),
    StitchScene(usize),
    Seek {
        t: f64,
        exact: bool,
    },
    SetIn(f64),
    SetOut(f64),
    SetRange(f64, f64),
    /// Play from a to b, then stop (Ctrl+click on a subtitle line).
    PlayRange(f64, f64),
    Clear,
    DeleteCue(usize),
    EditCueText(usize, String),
    RetimeCue(usize, f64, f64),
}

struct Data<'a> {
    time: f64,
    duration: f64,
    fps: f64,
    in_point: Option<f64>,
    out_point: Option<f64>,
    chapters: &'a [(f64, String)],
    /// Scenes from the last scan; `None` hides their lane.
    scenes: Option<&'a [SceneMark]>,
    cues: Option<&'a [Cue]>,
    cues_loading: bool,
    has_sub_track: bool,
    show_sub_lane: bool,
    thumbs: Option<&'a Thumbs>,
    waveform: Option<&'a Waveform>,
    show_audio_lane: bool,
    p: Palette,
}

/// Frames per thumbnail slot: the smallest step at least `min_frames` wide.
/// Slots sit on a fixed frame grid, so zooming only re-samples when the step
/// changes instead of on every pixel of zoom.
fn slot_frames(min_frames: f64) -> u64 {
    const STEPS: &[u64] = &[
        1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536,
        2048, 3072, 4096, 6144, 8192,
    ];
    STEPS
        .iter()
        .copied()
        .find(|&n| n as f64 >= min_frames)
        .unwrap_or(8192)
}

/// Thumbnails along the video lane. When a single frame is wider than a thumbnail,
/// every frame gets its own cell (with its frame number).
#[allow(clippy::too_many_arguments)]
fn filmstrip(
    painter: &egui::Painter,
    st: &mut TimelineState,
    d: &Data,
    thumbs: &Thumbs,
    lane: Rect,
    x_of: &dyn Fn(f64) -> f32,
    t_of: &dyn Fn(f32) -> f64,
    px_per_sec: f64,
) {
    if lane.width() <= 0.0 {
        return;
    }
    let h = lane.height();
    let tw = h * thumbs.width as f32 / THUMB_H as f32;
    let frame_px = (px_per_sec / d.fps) as f32;
    let painter = painter.with_clip_rect(lane);
    let n = slot_frames((tw / frame_px) as f64);
    let dt = n as f64 / d.fps;
    let slot_px = dt as f32 * px_per_sec as f32;
    let per_frame = n == 1;

    const FADE: f32 = 0.2;
    let time = painter.ctx().input(|i| i.time) as f32;
    let mut animating = false;
    let first = (t_of(lane.left()) / dt).floor() as i64;
    let last = (t_of(lane.right()) / dt).ceil() as i64;
    for k in first.max(0)..=last {
        let t = k as f64 * dt;
        let slot = Rect::from_min_size(pos2(x_of(t), lane.top()), vec2(slot_px, h));
        let (rect, uv) = if per_frame && slot_px > tw {
            // Wide frame cells: keep the picture's shape, centered.
            (
                Rect::from_center_size(slot.center(), vec2(tw, h)),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            )
        } else {
            // Fill the slot (it's at most ~1.5× a thumbnail wide) by cropping top/bottom.
            let visible = (tw / slot_px).min(1.0) * 0.5;
            (
                slot,
                Rect::from_min_max(pos2(0.0, 0.5 - visible), pos2(1.0, 0.5 + visible)),
            )
        };

        let thumb = thumbs.slot(t, dt);
        let loading = thumbs.loading(t);
        match thumb.exact {
            // The real frame for this slot: fade it in over whatever was there.
            Some((tex, age)) => {
                let alpha = (age / FADE).min(1.0);
                if alpha < 1.0 {
                    animating = true;
                    if let Some(prev) = thumb.before {
                        painter.image(prev.id(), rect, uv, Color32::from_gray(110));
                    }
                }
                painter.image(tex.id(), rect, uv, Color32::WHITE.gamma_multiply(alpha));
            }
            // Not decoded yet: show the nearest earlier frame, dimmed, with a shimmer.
            None if loading => {
                painter.rect_filled(rect, 0.0, d.p.bg2);
                if let Some(prev) = thumb.before {
                    painter.image(prev.id(), rect, uv, Color32::from_gray(90));
                }
                let phase = ((time * 0.8 - k as f32 * 0.07).rem_euclid(1.0) - 0.5).abs() * 2.0;
                painter.rect_filled(
                    rect,
                    0.0,
                    Color32::from_white_alpha((30.0 * (1.0 - phase)) as u8),
                );
                if rect.width() >= 22.0 {
                    let r = (h * 0.16).clamp(5.0, 9.0);
                    painter.circle_filled(rect.center(), r + 3.0, Color32::from_black_alpha(110));
                    super::widgets::spinner_arc(
                        &painter,
                        rect.center(),
                        r,
                        2.0,
                        Color32::WHITE,
                        k as f32 * 0.05,
                    );
                }
                animating = true;
            }
            // Fully loaded and no frame starts inside this slot: the earlier frame is correct.
            None => {
                if let Some(prev) = thumb.before {
                    painter.image(prev.id(), rect, uv, Color32::WHITE);
                }
            }
        }
        painter.vline(slot.left(), lane.y_range(), Stroke::new(1.0, d.p.bg0));
        if per_frame && frame_px >= 34.0 {
            let frame = (t * d.fps).round() as u64;
            painter.text(
                rect.left_bottom() + vec2(3.0, -2.0),
                Align2::LEFT_BOTTOM,
                frame.to_string(),
                FontId::monospace(9.0),
                Color32::WHITE,
            );
        }
    }
    if animating {
        painter.ctx().request_repaint();
    }
    st.thumb_request = Some((t_of(lane.left()), t_of(lane.right()), dt));
}

/// The audio lane: one bar per pixel column, height = loudest peak there.
fn waveform_lane(
    painter: &egui::Painter,
    d: &Data,
    lane: Rect,
    x_of: &dyn Fn(f64) -> f32,
    t_of: &dyn Fn(f32) -> f64,
    px_per_sec: f64,
) {
    let Some(wave) = d.waveform else {
        painter.text(
            pos2(lane.left() + 8.0, lane.center().y),
            Align2::LEFT_CENTER,
            "no audio track selected",
            FontId::proportional(11.0),
            d.p.fg_dim,
        );
        return;
    };
    let painter = painter.with_clip_rect(lane);
    let mid = lane.center().y;
    let half = lane.height() / 2.0 - 3.0;
    let color = d.p.ok.gamma_multiply(0.85);
    painter.hline(
        lane.x_range(),
        mid,
        Stroke::new(1.0, color.gamma_multiply(0.35)),
    );
    let file_end = x_of(d.duration).min(lane.right());
    // At high zoom one peak covers several pixels: step by that instead of by pixel.
    let step = ((px_per_sec / crate::waveform::PEAKS_PER_SEC) as f32).max(1.0);
    let mut missing_from = None;
    let mut x = lane.left();
    while x < file_end {
        let (a, b) = (t_of(x), t_of(x + step));
        match wave.peak(a, b) {
            Some(peak) => {
                // sqrt makes quiet dialogue visible next to loud music.
                let h = (peak.sqrt() * half).max(0.5);
                if step > 1.5 {
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x, mid - h), pos2(x + step - 1.0, mid + h)),
                        0.0,
                        color,
                    );
                } else {
                    painter.vline(x, mid - h..=mid + h, Stroke::new(1.0, color));
                }
            }
            None => {
                missing_from.get_or_insert(x);
            }
        }
        x += step;
    }
    if wave.loading()
        && let Some(x) = missing_from
    {
        painter.text(
            pos2(x + 8.0, mid),
            Align2::LEFT_CENTER,
            "reading audio…",
            FontId::proportional(11.0),
            d.p.fg_dim,
        );
        painter.ctx().request_repaint();
    }
}

/// Pick a ruler step (seconds) so labels are at least `min_px` apart.
fn ruler_step(px_per_sec: f64, fps: f64, min_px: f64) -> (f64, bool) {
    let frame = 1.0 / fps;
    for n in [1.0, 2.0, 5.0, 10.0] {
        if n * frame * px_per_sec >= min_px {
            return (n * frame, true);
        }
    }
    for s in [
        0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0,
    ] {
        if s * px_per_sec >= min_px {
            return (s, false);
        }
    }
    (7200.0, false)
}

fn show(ui: &mut egui::Ui, st: &mut TimelineState, d: &Data) -> Vec<Event> {
    let mut events = Vec::new();
    let p = d.p;
    let audio_h = if d.show_audio_lane { AUDIO_H } else { 0.0 };
    // Rows come from the whole track, not the visible part, so the lane doesn't change
    // height while scrolling.
    let cue_row = d
        .cues
        .filter(|_| d.show_sub_lane)
        .map(|cues| cue_rows(cues.iter().map(|c| (c.start, c.end))))
        .unwrap_or_default();
    st.sub_rows = if cue_row.contains(&1) { 2 } else { 1 };
    let subs_h = SUBS_H * st.sub_rows as f32;
    let scenes_h = if d.scenes.is_some() { SCENES_H } else { 0.0 };
    let lanes_h =
        RULER_H + VIDEO_H + scenes_h + audio_h + if d.show_sub_lane { subs_h } else { 0.0 };
    let size = vec2(
        ui.available_width(),
        ui.available_height().max(lanes_h + 4.0),
    );
    let (canvas, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(canvas);

    let track = Rect::from_min_max(pos2(canvas.left() + GUTTER, canvas.top()), canvas.max);
    let duration = d.duration.max(0.001);
    st.clamp(duration);
    let span = st.span(duration);
    let vs = st.view_start;
    let px_per_sec = track.width() as f64 / span;
    let frame_px = px_per_sec / d.fps;
    let x_of = |t: f64| track.left() + ((t - vs) * px_per_sec) as f32;
    let t_of = |x: f32| (vs + (x - track.left()) as f64 / px_per_sec).clamp(0.0, duration);
    // Seek targets snap to the start of the frame under the pointer.
    let snap = |t: f64| ((t * d.fps).floor() / d.fps).clamp(0.0, duration);

    // Follow the playhead when it moves out of view (playback, stepping, seeking).
    let time_moved = (d.time - st.last_time).abs() > 1e-6;
    st.last_time = d.time;
    if st.drag.is_none()
        && st.restore_time.is_none()
        && time_moved
        && (d.time < vs || d.time > vs + span)
    {
        st.view_start = d.time - span * 0.05;
        st.clamp(duration);
    }

    // Rows
    let ruler = Rect::from_min_size(track.min, vec2(track.width(), RULER_H));
    let video = Rect::from_min_size(
        pos2(track.left(), ruler.bottom()),
        vec2(track.width(), VIDEO_H),
    );
    let pans = Rect::from_min_size(
        pos2(track.left(), video.bottom()),
        vec2(track.width(), scenes_h),
    );
    let audio = Rect::from_min_size(
        pos2(track.left(), pans.bottom()),
        vec2(track.width(), audio_h),
    );
    let subs = Rect::from_min_size(
        pos2(track.left(), audio.bottom()),
        vec2(track.width(), subs_h),
    );
    let sub_row = |row: u8| {
        let top = subs.top() + SUBS_H * f32::from(row);
        top..=top + SUBS_H
    };
    let content_bottom = if d.show_sub_lane {
        subs.bottom()
    } else {
        audio.bottom()
    };

    painter.rect_filled(canvas, 0.0, p.bg0);
    painter.rect_filled(
        Rect::from_min_max(canvas.min, pos2(track.left(), canvas.bottom())),
        0.0,
        p.bg1,
    );
    painter.rect_filled(ruler, 0.0, p.bg1);
    let label = |y: f32, text: &str| {
        painter.text(
            pos2(canvas.left() + 8.0, y),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(11.0),
            p.fg_dim,
        );
    };
    label(video.center().y, "V1");
    if d.scenes.is_some() {
        label(pans.center().y, "Pans");
        painter.hline(track.x_range(), pans.top(), Stroke::new(1.0, p.bg1));
    }
    if d.show_audio_lane {
        label(audio.center().y, "A1");
        painter.hline(track.x_range(), audio.top(), Stroke::new(1.0, p.bg1));
        waveform_lane(&painter, d, audio, &x_of, &t_of, px_per_sec);
    }
    if d.show_sub_lane {
        for row in 0..st.sub_rows as u8 {
            let y = sub_row(row);
            label((y.start() + y.end()) / 2.0, &format!("S{}", row + 1));
            painter.hline(track.x_range(), *y.start(), Stroke::new(1.0, p.bg1));
        }
    }

    // Ruler ticks
    let (step, frame_steps) = ruler_step(px_per_sec, d.fps, 90.0);
    let minor = if frame_steps {
        step / step.round().max(1.0)
    } else {
        step / 5.0
    };
    let mut t = (vs / minor).floor() * minor;
    while t <= vs + span {
        let x = x_of(t);
        let major = ((t / step).round() * step - t).abs() < minor * 0.01;
        let h = if major { 9.0 } else { 4.0 };
        painter.vline(
            x,
            ruler.bottom() - h..=ruler.bottom(),
            Stroke::new(1.0, p.fg_dim),
        );
        if major {
            // Zoomed to individual frames: label frame numbers.
            let text = if frame_steps {
                format!("f{}", (t * d.fps).round() as u64)
            } else {
                fmt_ruler(t, step < 1.0)
            };
            painter.text(
                pos2(x + 3.0, ruler.top() + 2.0),
                Align2::LEFT_TOP,
                text,
                FontId::monospace(10.0),
                p.fg_dim,
            );
        }
        t += minor;
    }
    // Frame grid when zoomed in far enough to see individual frames.
    if frame_px >= 10.0 {
        let mut f = (vs * d.fps).floor();
        while f / d.fps <= vs + span {
            let x = x_of(f / d.fps);
            painter.vline(x, ruler.bottom()..=content_bottom, Stroke::new(1.0, p.bg1));
            f += 1.0;
        }
    }

    // Video lane
    let file_rect =
        Rect::from_x_y_ranges(x_of(0.0)..=x_of(duration), video.y_range()).shrink2(vec2(0.0, 4.0));
    painter.rect_filled(
        file_rect.intersect(track),
        3.0,
        p.accent.gamma_multiply(0.30),
    );
    st.thumb_request = None;
    if let Some(thumbs) = d.thumbs {
        filmstrip(
            &painter,
            st,
            d,
            thumbs,
            file_rect.intersect(track),
            &x_of,
            &t_of,
            px_per_sec,
        );
    }
    for (t, title) in d.chapters {
        let x = x_of(*t);
        if track.x_range().contains(x) {
            painter.vline(x, video.y_range(), Stroke::new(2.0, p.chapter));
            painter.text(
                pos2(x + 4.0, video.top() + 5.0),
                Align2::LEFT_TOP,
                title,
                FontId::proportional(11.0),
                p.chapter,
            );
        }
    }

    // Stitchable scenes
    let hover = resp.hover_pos();
    let mut hovered_scene: Option<&SceneMark> = None;
    for scene in d.scenes.unwrap_or(&[]) {
        if scene.end < vs || scene.start > vs + span {
            continue;
        }
        let r = Rect::from_x_y_ranges(x_of(scene.start)..=x_of(scene.end), pans.y_range())
            .shrink2(vec2(0.0, 3.0));
        let r = if r.width() < 3.0 {
            r.expand2(vec2(1.5, 0.0))
        } else {
            r
        }
        .intersect(track);
        if !r.is_positive() {
            continue;
        }
        let is_hovered = hover.is_some_and(|h| r.contains(h));
        if is_hovered {
            hovered_scene = Some(scene);
        }
        let color = match scene.state {
            SceneState::Found => p.accent,
            SceneState::Pending => p.fg_dim,
            SceneState::Passed => p.ok,
            SceneState::Failed => p.error,
        };
        let alpha = match (scene.state, is_hovered) {
            (SceneState::Failed, _) => 0.35,
            (_, true) => 0.95,
            _ => 0.7,
        };
        painter.rect_filled(r, 2.0, color.gamma_multiply(alpha));
        if scene.selected {
            painter.rect_stroke(r, 2.0, Stroke::new(2.0, p.marker), egui::StrokeKind::Inside);
        }
        if r.width() > 34.0 {
            painter.with_clip_rect(r.shrink(2.0)).text(
                pos2(r.left() + 4.0, r.center().y),
                Align2::LEFT_CENTER,
                &scene.label,
                FontId::proportional(11.0),
                if p.dark {
                    Color32::BLACK
                } else {
                    Color32::WHITE
                },
            );
        }
    }

    // Subtitle lane
    let mut hovered_cue: Option<&Cue> = None;
    let mut hovered_idx: Option<usize> = None;
    let mut cue_rects: Vec<(usize, Rect)> = Vec::new();
    if d.show_sub_lane {
        match d.cues {
            Some(cues) => {
                for (idx, cue) in cues
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.end >= vs && c.start <= vs + span)
                {
                    let mut r = Rect::from_x_y_ranges(
                        x_of(cue.start)..=x_of(cue.end),
                        sub_row(cue_row[idx]),
                    )
                    .shrink2(vec2(0.0, 3.0));
                    if r.width() < 2.0 {
                        r = r.expand2(vec2(1.0, 0.0));
                    }
                    // A cue running off either end must not cover the lane labels, and its
                    // text then starts at the visible edge instead of off-screen.
                    let r = r.intersect(track);
                    if !r.is_positive() {
                        continue;
                    }
                    cue_rects.push((idx, r));
                    let is_hovered = hover.is_some_and(|h| r.contains(h));
                    if is_hovered {
                        hovered_cue = Some(cue);
                        hovered_idx = Some(idx);
                    }
                    // The clicked-on, sticky selection — what Delete acts on from the
                    // keyboard. Independent of the playhead, so playback moving past it
                    // doesn't change what gets deleted.
                    let is_selected = st.selected_cue == Some(idx);
                    let fill = p
                        .subtitle
                        .gamma_multiply(if is_hovered { 0.9 } else { 0.55 });
                    painter.rect_filled(r, 2.0, fill);
                    if is_selected {
                        painter.rect_stroke(
                            r,
                            2.0,
                            Stroke::new(2.0, p.marker),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if st.editing_cue.as_ref().is_some_and(|(i, _)| *i == idx) {
                        let (_, buf) = st.editing_cue.as_mut().unwrap();
                        let edit = egui::TextEdit::singleline(buf)
                            .id_salt(("subtitle_edit", idx))
                            .font(FontId::proportional(11.0))
                            .desired_width(r.width().max(10.0));
                        let out = ui.put(r, edit).on_hover_text(
                            "Use \\N for a line break. Enter saves; Escape cancels.",
                        );
                        // `lost_focus()` already covers Enter (TextEdit's own
                        // surrender_focus) and Escape (egui's global clear-focus-on-Escape)
                        // — the canonical `lost_focus() && key_pressed(Enter)` pattern.
                        // "Clicked away" needs its own detection (nothing else in this
                        // custom-painted canvas naturally steals focus the way a normal
                        // widget would), but only once this field has *actually* gained
                        // focus: otherwise the very click on "Edit text…" that opened it
                        // — which lands outside `r`, over the context menu — reads as an
                        // immediate click-away and discards the edit before it starts.
                        let commit = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let clicked_away = out.has_focus()
                            && ui.input(|i| {
                                i.pointer.any_pressed()
                                    && i.pointer.press_origin().is_some_and(|p| !r.contains(p))
                            });
                        if out.lost_focus() || clicked_away {
                            let (idx, text) = st.editing_cue.take().unwrap();
                            if commit {
                                events.push(Event::EditCueText(idx, text));
                            }
                        } else if !out.has_focus() {
                            out.request_focus();
                        }
                    } else if r.width() > 28.0 {
                        let text_painter = painter.with_clip_rect(r.shrink(2.0).intersect(track));
                        text_painter.text(
                            pos2(r.left() + 4.0, r.center().y),
                            Align2::LEFT_CENTER,
                            &cue.text,
                            FontId::proportional(11.0),
                            if p.dark {
                                Color32::BLACK
                            } else {
                                Color32::WHITE
                            },
                        );
                    }
                }
            }
            None => {
                let msg = if d.cues_loading {
                    "reading subtitles…"
                } else if d.has_sub_track {
                    "subtitle timing unavailable for this track"
                } else {
                    "no subtitle track selected"
                };
                painter.text(
                    pos2(track.left() + 8.0, subs.center().y),
                    Align2::LEFT_CENTER,
                    msg,
                    FontId::proportional(11.0),
                    p.fg_dim,
                );
            }
        }
    }

    // In/Out range
    if d.in_point.is_some() || d.out_point.is_some() {
        let a = d.in_point.unwrap_or(0.0);
        let b = d.out_point.unwrap_or(duration);
        let range =
            Rect::from_x_y_ranges(x_of(a)..=x_of(b), ruler.top()..=content_bottom).intersect(track);
        painter.rect_filled(range, 0.0, p.marker.gamma_multiply(0.10));
        let ruler_band =
            Rect::from_x_y_ranges(range.x_range(), ruler.bottom() - 4.0..=ruler.bottom());
        painter.rect_filled(ruler_band, 0.0, p.marker.gamma_multiply(0.8));
    }
    for (t, tag) in [(d.in_point, "I"), (d.out_point, "O")] {
        let Some(t) = t else { continue };
        let x = x_of(t);
        if !track.x_range().contains(x) {
            continue;
        }
        painter.vline(x, ruler.top()..=content_bottom, Stroke::new(1.5, p.marker));
        let flag = if tag == "I" {
            Rect::from_min_size(pos2(x, ruler.top()), vec2(12.0, 12.0))
        } else {
            Rect::from_min_size(pos2(x - 12.0, ruler.top()), vec2(12.0, 12.0))
        };
        painter.rect_filled(flag, 1.0, p.marker);
        painter.text(
            flag.center(),
            Align2::CENTER_CENTER,
            tag,
            FontId::monospace(9.0),
            Color32::BLACK,
        );
    }

    // Hover line
    if let Some(h) = hover
        && track.contains(h)
        && st.drag.is_none()
    {
        painter.vline(
            h.x,
            ruler.top()..=content_bottom,
            Stroke::new(1.0, p.fg_dim.gamma_multiply(0.5)),
        );
    }

    // Playhead
    let head_t = match st.drag {
        Some(Drag::In | Drag::Out | Drag::Range { .. }) => st.restore_time.unwrap_or(d.time),
        _ => st.scrub.unwrap_or(d.time),
    };
    let hx = x_of(head_t);
    if track.x_range().contains(hx) {
        painter.vline(
            hx,
            ruler.top()..=canvas.bottom(),
            Stroke::new(2.0, p.playhead),
        );
        let head = [
            pos2(hx - 6.0, ruler.top()),
            pos2(hx + 6.0, ruler.top()),
            pos2(hx + 6.0, ruler.top() + 8.0),
            pos2(hx, ruler.top() + 14.0),
            pos2(hx - 6.0, ruler.top() + 8.0),
        ];
        painter.add(egui::Shape::convex_polygon(
            head.to_vec(),
            p.playhead,
            Stroke::NONE,
        ));
    }

    // ---- interaction ----------------------------------------------------
    let near_in = |x: f32| {
        d.in_point
            .is_some_and(|t| (-6.0..=14.0).contains(&(x - x_of(t))))
    };
    let near_out = |x: f32| {
        d.out_point
            .is_some_and(|t| (-14.0..=6.0).contains(&(x - x_of(t))))
    };
    let precise = frame_px >= 3.0;
    let frame = 1.0 / d.fps;
    let range = (d.in_point.is_some() || d.out_point.is_some())
        .then(|| (d.in_point.unwrap_or(0.0), d.out_point.unwrap_or(duration)));
    // The playhead's handle in the ruler; grabbing it scrubs, even inside the range
    // band (which would otherwise move the selection).
    let near_head = |pos: egui::Pos2| {
        pos.y <= ruler.bottom() && track.x_range().contains(hx) && (pos.x - hx).abs() <= 7.0
    };
    let in_range_band = |pos: egui::Pos2| {
        range.is_some_and(|(a, b)| {
            pos.y <= ruler.bottom() && pos.x > x_of(a) + 6.0 && pos.x < x_of(b) - 6.0
        })
    };
    // Marker edges snap to subtitle line boundaries and chapters (hold Shift to disable).
    let no_snap = ui.input(|i| i.modifiers.shift);
    let snap_edge = |t: f64| -> f64 {
        if no_snap {
            return t;
        }
        let x = x_of(t);
        let candidates = d
            .cues
            .unwrap_or(&[])
            .iter()
            .filter(|c| c.end >= vs && c.start <= vs + span)
            .flat_map(|c| [c.start, c.end])
            .chain(d.chapters.iter().map(|(t, _)| *t))
            .chain(
                d.scenes
                    .unwrap_or(&[])
                    .iter()
                    .flat_map(|s| [s.start, s.end]),
            );
        candidates
            .map(|c| (c, (x_of(c) - x).abs()))
            .filter(|(_, dx)| *dx <= 7.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(t, |(c, _)| c)
    };
    // Subtitle cue edges/body, for retiming by drag.
    let near_cue_edge = |pos: egui::Pos2| -> Option<(usize, bool)> {
        if pos.y < subs.top() || pos.y > subs.bottom() {
            return None;
        }
        cue_rects.iter().find_map(|&(idx, r)| {
            if (pos.x - r.left()).abs() <= 5.0 {
                Some((idx, true))
            } else if (pos.x - r.right()).abs() <= 5.0 {
                Some((idx, false))
            } else {
                None
            }
        })
    };
    let in_cue_body = |pos: egui::Pos2| -> Option<usize> {
        if pos.y < subs.top() || pos.y > subs.bottom() {
            return None;
        }
        cue_rects
            .iter()
            .find(|&&(_, r)| pos.x > r.left() + 5.0 && pos.x < r.right() - 5.0)
            .map(|&(idx, _)| idx)
    };

    if st.editing_cue.is_none() {
        // Cursor feedback for the grabbable parts.
        if st.drag.is_none()
            && let Some(h) = hover
            && track.contains(h)
        {
            if near_in(h.x) || near_out(h.x) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            } else if near_head(h) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            } else if in_range_band(h) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            } else if near_cue_edge(h).is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            } else if in_cue_body(h).is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
        }

        if resp.drag_started()
            && let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or(resp.interact_pointer_pos())
        {
            let middle = ui.input(|i| i.pointer.middle_down());
            st.restore_time = Some(d.time);
            st.drag = Some(if middle || ui.input(|i| i.modifiers.alt) {
                Drag::Pan {
                    start_x: pos.x,
                    start_view: st.view_start,
                }
            } else if near_in(pos.x) && (!near_out(pos.x) || pos.x >= x_of(d.in_point.unwrap())) {
                Drag::In
            } else if near_out(pos.x) {
                Drag::Out
            } else if near_head(pos) {
                Drag::Scrub
            } else if in_range_band(pos) {
                let (a, b) = range.unwrap();
                Drag::Range {
                    grab: t_of(pos.x),
                    a,
                    b,
                }
            } else if let Some((idx, start_edge)) = near_cue_edge(pos) {
                Drag::SubEdge { idx, start_edge }
            } else if let Some(idx) = in_cue_body(pos) {
                let c = &d.cues.unwrap()[idx];
                Drag::SubMove {
                    idx,
                    grab: t_of(pos.x),
                    a: c.start,
                    b: c.end,
                }
            } else {
                Drag::Scrub
            });
        }
        if resp.dragged()
            && let (Some(drag), Some(pos)) = (st.drag, resp.interact_pointer_pos())
        {
            let t = snap(t_of(pos.x));
            match drag {
                Drag::Scrub => {
                    st.scrub = Some(t);
                    events.push(Event::Seek { t, exact: precise });
                }
                Drag::In => {
                    let limit = d.out_point.map_or(duration, |o| o - frame);
                    let t = snap_edge(t).min(limit);
                    st.marker_preview = Some(MarkerPreview::In(t));
                    events.push(Event::SetIn(t));
                    events.push(Event::Seek { t, exact: precise });
                }
                Drag::Out => {
                    let limit = d.in_point.map_or(0.0, |i| i + frame);
                    let t = snap_edge(t).max(limit);
                    st.marker_preview = Some(MarkerPreview::Out(t));
                    events.push(Event::SetOut(t));
                    events.push(Event::Seek { t, exact: precise });
                }
                Drag::Range { grab, a, b } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    let len = b - a;
                    let mut start =
                        snap(a + (t_of(pos.x) - grab)).clamp(0.0, (duration - len).max(0.0));
                    // Snap whichever edge is close to something.
                    let snapped_start = snap_edge(start);
                    let snapped_end = snap_edge(start + len) - len;
                    if snapped_start != start {
                        start = snapped_start;
                    } else if (snapped_end - start).abs() > 1e-9 {
                        start = snapped_end;
                    }
                    st.marker_preview = Some(MarkerPreview::Range(start, start + len));
                    events.push(Event::SetRange(start, start + len));
                    events.push(Event::Seek {
                        t: start,
                        exact: precise,
                    });
                }
                Drag::Pan {
                    start_x,
                    start_view,
                } => {
                    st.view_start = start_view - (pos.x - start_x) as f64 / px_per_sec;
                    st.clamp(duration);
                }
                Drag::SubEdge { idx, start_edge } => {
                    if let Some(cue) = d.cues.and_then(|c| c.get(idx)) {
                        let (new_start, new_end) = if start_edge {
                            (snap_edge(t).min(cue.end - frame).max(0.0), cue.end)
                        } else {
                            (cue.start, snap_edge(t).max(cue.start + frame).min(duration))
                        };
                        events.push(Event::RetimeCue(idx, new_start, new_end));
                    }
                }
                Drag::SubMove { idx, grab, a, b } => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    let len = b - a;
                    let start =
                        snap(a + (t_of(pos.x) - grab)).clamp(0.0, (duration - len).max(0.0));
                    events.push(Event::RetimeCue(idx, start, start + len));
                }
            }
        }
        if resp.drag_stopped() {
            match (st.drag, st.restore_time) {
                (Some(Drag::Scrub), _) => {
                    if let Some(t) = resp.interact_pointer_pos().map(|p| snap(t_of(p.x))) {
                        events.push(Event::Seek { t, exact: true });
                    }
                }
                // The preview showed the marker's frame while dragging; go back.
                (Some(Drag::In | Drag::Out | Drag::Range { .. }), Some(t)) => {
                    events.push(Event::Seek { t, exact: true });
                }
                _ => {}
            }
            st.drag = None;
            st.scrub = None;
            st.restore_time = None;
            st.marker_preview = None;
        }

        let ctrl = ui.input(|i| i.modifiers.command);
        if resp.double_clicked() {
            if let Some(cue) = hovered_cue {
                events.push(Event::SetRange(cue.start, cue.end));
            } else if let Some(scene) = hovered_scene {
                events.push(Event::MarkScene(scene.index));
            }
        } else if resp.clicked()
            && let Some(pos) = resp.interact_pointer_pos()
            && track.contains(pos)
        {
            if let Some(scene) = hovered_scene {
                events.push(Event::SelectScene(scene.index));
            } else {
                match hovered_cue {
                    Some(cue) if ctrl => {
                        st.selected_cue = hovered_idx;
                        events.push(Event::PlayRange(cue.start, cue.end));
                    }
                    Some(cue) => {
                        st.selected_cue = hovered_idx;
                        events.push(Event::Seek {
                            t: cue.start,
                            exact: true,
                        });
                    }
                    None => {
                        st.selected_cue = None;
                        events.push(Event::Seek {
                            t: snap(t_of(pos.x)),
                            exact: true,
                        });
                    }
                }
            }
        }
    }

    // Ctrl+wheel zooms around the pointer (egui reports it as a zoom gesture, which also
    // covers trackpad pinch); the plain wheel scrolls left/right.
    if let Some(h) = hover
        && track.contains(h)
    {
        let (delta, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
        if zoom != 1.0 {
            st.zoom(1.0 / zoom as f64, Some(t_of(h.x)), duration);
        } else {
            let pan_px = delta.x + delta.y;
            if pan_px != 0.0 {
                st.view_start -= pan_px as f64 / px_per_sec;
                st.clamp(duration);
            }
        }
    }

    // One tooltip with a fixed width: the time under the pointer, plus the subtitle line.
    if st.drag.is_none()
        && let Some(h) = hover
        && track.contains(h)
    {
        let t = t_of(h.x);
        resp.clone().on_hover_ui_at_pointer(|ui| {
            ui.set_width(300.0);
            ui.label(
                RichText::new(format!("{}  ·  f{}", fmt_time(t), (t * d.fps).floor() as u64))
                    .monospace()
                    .small(),
            );
            if let Some(scene) = hovered_scene {
                ui.add_space(2.0);
                ui.label(RichText::new(&scene.label).strong());
                ui.label(
                    RichText::new(format!(
                        "{} → {}  ({:.2}s)",
                        fmt_time(scene.start),
                        fmt_time(scene.end),
                        scene.end - scene.start
                    ))
                    .weak()
                    .small(),
                );
                let (id, size) = scene.texture;
                let k = (300.0 / size.x.max(1.0)).min(200.0 / size.y.max(1.0));
                ui.add(egui::Image::new((id, size * k)));
                ui.label(
                    RichText::new("Click: select and go to this scene\nDouble-click: mark as In/Out\nRight-click: stitch it")
                        .weak()
                        .small(),
                );
            } else if let Some(cue) = hovered_cue {
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(&cue.text).strong()).wrap());
                ui.label(
                    RichText::new(format!(
                        "{} → {}  ({:.2}s)",
                        fmt_time(cue.start),
                        fmt_time(cue.end),
                        cue.end - cue.start
                    ))
                    .weak()
                    .small(),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "Click: select this line (outlined) and go to it — Delete removes the selected line\nDouble-click: mark as In/Out\nCtrl+click: play just this line\nRight-click: edit or delete this line",
                    )
                    .weak()
                    .small(),
                );
            } else if near_in(h.x) || near_out(h.x) {
                ui.label(RichText::new("Drag to move (hold Shift to not snap)").weak().small());
            } else if in_range_band(h) {
                ui.label(RichText::new("Drag to move the whole range").weak().small());
            }
        });
    }

    // Right-click menu
    let click_t = ui
        .ctx()
        .pointer_interact_pos()
        .filter(|p| track.contains(*p))
        .map(|p| snap(t_of(p.x)));
    let menu_t_id = ui.scope_id().with("timeline_menu_t");
    if resp.secondary_clicked()
        && let Some(t) = click_t
    {
        ui.data_mut(|data| data.insert_temp(menu_t_id, t));
    }
    resp.context_menu(|ui| {
        let t = ui
            .data(|data| data.get_temp::<f64>(menu_t_id))
            .unwrap_or(d.time);
        ui.label(RichText::new(fmt_time(t)).weak());
        if ui.button("Set In here").clicked() {
            events.push(Event::SetIn(t));
        }
        if ui.button("Set Out here").clicked() {
            events.push(Event::SetOut(t));
        }
        let menu_cue: Option<(usize, &Cue)> = hovered_idx.zip(hovered_cue).or_else(|| {
            d.cues.and_then(|c| {
                c.iter()
                    .enumerate()
                    .find(|(_, cue)| cue.start <= t && t < cue.end)
            })
        });
        if let Some((_, cue)) = menu_cue
            && ui.button("Mark this subtitle line").clicked()
        {
            events.push(Event::SetRange(cue.start, cue.end));
        }
        let menu_scene = d
            .scenes
            .unwrap_or(&[])
            .iter()
            .find(|s| s.start <= t && t <= s.end);
        if let Some(scene) = menu_scene {
            if ui.button("Mark this scene").clicked() {
                events.push(Event::MarkScene(scene.index));
            }
            if ui.button("Stitch this scene…").clicked() {
                events.push(Event::StitchScene(scene.index));
            }
        }
        if let Some((idx, cue)) = menu_cue {
            if ui.button("Edit text…").clicked() {
                st.editing_cue = Some((idx, cue.edit_text()));
            }
            if ui.button("Delete subtitle").clicked() {
                events.push(Event::DeleteCue(idx));
            }
        }
        if ui
            .add_enabled(
                d.in_point.is_some() && d.out_point.is_some(),
                egui::Button::new("Stitch Selection…"),
            )
            .clicked()
        {
            events.push(Event::StitchSelection);
        }
        if ui.button("Clear In/Out").clicked() {
            events.push(Event::Clear);
        }
        ui.separator();
        if let (Some(a), Some(b)) = (d.in_point, d.out_point)
            && ui.button("Zoom to In/Out").clicked()
        {
            st.zoom_to(a, b, duration);
        }
        if ui.button("Fit whole file").clicked() {
            st.fit();
        }
    });

    events
}

impl App {
    pub(super) fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        self.timeline_rect = ui.max_rect();
        let p = self.palette;
        let duration = self.player.duration;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Timeline").strong());
            ui.separator();
            self.action_button(ui, Action::ZoomOut, icon::ZOOM_OUT);
            self.action_button(ui, Action::ZoomIn, icon::ZOOM_IN);
            self.action_button(ui, Action::ZoomFit, icon::FIT);
            ui.separator();
            ui.checkbox(&mut self.settings.show_audio_lane, "Audio");
            ui.checkbox(&mut self.settings.show_sub_lane, "Subtitles");
            if self.cues.as_ref().is_some_and(|c| c.loading()) {
                ui.add(egui::Spinner::new().size(12.0));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.has_range() {
                    let (a, b) = self.clip_range();
                    ui.label(
                        RichText::new(format!("In {}  ·  Out {}  ·  {:.3}s", fmt_time(a), fmt_time(b), b - a))
                            .color(p.marker)
                            .monospace(),
                    );
                } else {
                    let i = self.settings.keymap.text(Action::SetIn);
                    let o = self.settings.keymap.text(Action::SetOut);
                    let x = self.settings.keymap.text(Action::MarkSubtitleLine);
                    let del = self.settings.keymap.text(Action::DeleteSubtitleLine);
                    ui.weak(format!(
                        "{i}/{o} set In/Out · {x} marks the current subtitle line · click a line to select it (outlined), {del} deletes it · wheel zooms · Alt-drag pans"
                    ));
                }
            });
        });

        if self.player.file.is_none() {
            ui.centered_and_justified(|ui| ui.weak("No video"));
            return;
        }

        let scenes = self.scene_marks(&ui.ctx().clone());
        let data = Data {
            scenes: scenes.as_deref(),
            time: self.player.time,
            duration,
            fps: self.player.fps,
            in_point: self.in_point,
            out_point: self.out_point,
            chapters: &self.player.chapters,
            cues: self
                .cues
                .as_ref()
                .filter(|c| !c.loading())
                .map(|c| c.cues.as_slice()),
            cues_loading: self.cues.as_ref().is_some_and(|c| c.loading()),
            has_sub_track: self.player.sid.is_some(),
            show_sub_lane: self.settings.show_sub_lane,
            thumbs: self.thumbs.as_ref(),
            waveform: self.waveform.as_ref(),
            show_audio_lane: self.settings.show_audio_lane,
            p,
        };
        let events = show(ui, &mut self.timeline, &data);
        if let (Some(thumbs), Some((a, b, spacing))) =
            (&mut self.thumbs, self.timeline.thumb_request)
        {
            thumbs.request(a, b, spacing);
        }
        for ev in events {
            match ev {
                Event::Seek { t, exact } => self.player.seek(t, exact),
                Event::SetIn(t) => self.set_in_at(t),
                Event::SetOut(t) => self.set_out_at(t),
                Event::SetRange(a, b) => self.set_range(a, b),
                Event::PlayRange(a, b) => self.play_range(a, b),
                Event::StitchSelection => self.pending.push(Action::StitchSelection),
                Event::SelectScene(i) => {
                    self.select_scene(i, false);
                    self.scenes.scroll = true;
                }
                Event::MarkScene(i) => self.mark_scene(i),
                Event::StitchScene(i) => self.stitch_scene(i),
                Event::Clear => self.pending.push(Action::ClearInOut),
                Event::DeleteCue(idx) => self.delete_cue(idx),
                Event::EditCueText(idx, text) => self.set_cue_text(idx, text),
                Event::RetimeCue(idx, a, b) => self.retime_cue(idx, a, b),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_cues_use_a_second_row() {
        // Back-to-back lines stay on one row.
        assert_eq!(cue_rows([(0.0, 2.0), (2.0, 4.0)].into_iter()), [0, 0]);
        // A sign held under three dialogue lines: the dialogue moves to row two and
        // comes back once the sign is gone.
        let spans = [(0.0, 10.0), (1.0, 3.0), (3.0, 5.0), (10.0, 12.0)];
        assert_eq!(cue_rows(spans.into_iter()), [0, 1, 1, 0]);
        // Three at once: the third shares the row that frees up first.
        assert_eq!(
            cue_rows([(0.0, 10.0), (1.0, 4.0), (2.0, 5.0)].into_iter()),
            [0, 1, 1]
        );
        // Order in the slice doesn't matter (a retimed cue isn't re-sorted).
        assert_eq!(cue_rows([(5.0, 8.0), (0.0, 6.0)].into_iter()), [1, 0]);
    }

    #[test]
    fn ruler_steps() {
        // Whole 24 min episode in 1200px: 1 px ≈ 1.2 s → 2 min labels.
        assert_eq!(ruler_step(1200.0 / 1440.0, 23.976, 90.0), (120.0, false));
        // Very zoomed in: individual frames.
        assert!(ruler_step(4000.0, 23.976, 90.0).1);
    }

    #[test]
    fn zoom_keeps_anchor() {
        let mut st = TimelineState::default();
        st.zoom(0.5, Some(600.0), 1440.0);
        assert_eq!(st.view_len, Some(720.0));
        assert!((st.view_start - 300.0).abs() < 1e-9);
        st.zoom(4.0, None, 1440.0);
        assert_eq!(st.view_len, None, "zooming past the file length fits");
    }
}
