//! "Find stitchable scenes": a whole-video scan on its own thread, its results
//! list in the Stitch tab, and navigation between the scenes it found. The
//! search itself belongs to `crate::stitch::scan`.
use super::App;
use super::timeline::{SceneMark, SceneState};
use crate::{
    fonts::icon,
    keymap::Action,
    stitch::scan::{self, Check, Event, ScanJob, Scene},
    theme::Palette,
    util::fmt_time,
};
use crossbeam_channel::{Receiver, unbounded};
use eframe::egui::{self, RichText, vec2};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

enum Message {
    Event(Event),
    Done(Result<usize, String>),
}

struct Running {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Message>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    /// The file the results belong to.
    file: Option<PathBuf>,
    running: Option<Running>,
    scenes: Vec<Scene>,
    textures: Vec<Option<egui::TextureHandle>>,
    progress: f32,
    stage: &'static str,
    /// The last scan finished (results are complete).
    finished: bool,
    thorough: bool,
    error: Option<String>,
    pub(super) selected: Option<usize>,
    show_rejected: bool,
    by_travel: bool,
    /// Bring the selected scene into view in the list (selected elsewhere).
    pub(super) scroll: bool,
    /// The scene whose panorama covers the player, until playback moves on.
    showing: Option<Showing>,
}

#[derive(Clone, Copy)]
struct Showing {
    index: usize,
    /// The player has paused since: playing again closes the panorama.
    paused: bool,
}

impl State {
    /// Whether the timeline shows the scenes lane.
    pub(super) fn has_lane(&self) -> bool {
        self.running.is_some() || !self.scenes.is_empty()
    }

    pub(super) fn progress(&self) -> Option<f32> {
        self.running.as_ref().map(|_| self.progress)
    }

    fn visible(&self, i: usize) -> bool {
        self.show_rejected || !matches!(self.scenes[i].check, Check::Failed(_))
    }

    /// Scenes shown in the list and on the timeline, in time order.
    fn shown(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.scenes.len()).filter(|&i| self.visible(i))
    }

    fn rejected(&self) -> usize {
        self.scenes
            .iter()
            .filter(|s| matches!(s.check, Check::Failed(_)))
            .count()
    }

    fn texture(&mut self, ctx: &egui::Context, i: usize) -> egui::TextureHandle {
        if self.textures.len() < self.scenes.len() {
            self.textures.resize(self.scenes.len(), None);
        }
        self.textures[i]
            .get_or_insert_with(|| {
                let image = &self.scenes[i].preview;
                ctx.load_texture(
                    format!("stitch-scene-{i}"),
                    egui::ColorImage::from_rgba_unmultiplied(
                        [image.width() as usize, image.height() as usize],
                        image.as_raw(),
                    ),
                    egui::TextureOptions::LINEAR,
                )
            })
            .clone()
    }
}

fn arrow(direction: &str) -> &'static str {
    match direction {
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        _ => "↗",
    }
}

fn state_of(check: &Check) -> SceneState {
    match check {
        Check::Unchecked => SceneState::Found,
        Check::Pending => SceneState::Pending,
        Check::Passed { .. } => SceneState::Passed,
        Check::Failed(_) => SceneState::Failed,
    }
}

impl App {
    pub(super) fn find_scenes(&mut self, ctx: &egui::Context) {
        if self.scenes.running.is_some() {
            return;
        }
        let Some(input) = self.player.file.clone() else {
            return self.error("Open a video first");
        };
        if self.tool_status.ffmpeg.is_err() {
            return self.error("Finding stitchable scenes needs FFmpeg. Check Options → Export.");
        }
        let job = ScanJob {
            input: input.clone(),
            duration: self.player.duration,
            source_fps: self.player.fps,
            range: None,
            options: self.settings.stitch.clone(),
            thorough: self.settings.scene_scan_thorough,
        };
        let thorough = job.thorough;
        let id = self.next_job_id;
        self.next_job_id += 1;
        let ffmpeg = self.tools.ffmpeg.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = unbounded();
        let thread = {
            let cancel = cancel.clone();
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name("scene-scan".into())
                .spawn(move || {
                    let send = |message| {
                        let _ = tx.send(message);
                        ctx.request_repaint();
                    };
                    let result = scan::scan(&ffmpeg, id, &job, &cancel, |event| {
                        send(Message::Event(event))
                    });
                    match &result {
                        Ok(n) => crate::log::info("stitch", format!("scene scan found {n} pans")),
                        Err(_) if cancel.load(Ordering::Relaxed) => {
                            crate::log::info("stitch", "scene scan cancelled")
                        }
                        Err(e) => crate::log::error("stitch", format!("scene scan: {e:#}")),
                    }
                    send(Message::Done(result.map_err(|e| format!("{e:#}"))));
                })
        };
        let thread = match thread {
            Ok(thread) => thread,
            Err(e) => return self.error(format!("Could not start the scan: {e}")),
        };
        self.scenes = State {
            file: Some(input),
            running: Some(Running {
                cancel,
                rx,
                thread: Some(thread),
            }),
            stage: "Starting",
            thorough,
            show_rejected: self.scenes.show_rejected,
            by_travel: self.scenes.by_travel,
            ..Default::default()
        };
        self.settings.show_inspector = true;
        self.settings.side_tab = super::SideTab::Stitch;
    }

    pub(super) fn cancel_scene_scan(&mut self) {
        if let Some(running) = &self.scenes.running {
            running.cancel.store(true, Ordering::Relaxed);
            self.scenes.stage = "Cancelling…";
        }
    }

    /// Take scan results, and drop them when their file is no longer open.
    pub(super) fn poll_scenes(&mut self) {
        if self.scenes.file.is_some() && self.scenes.file != self.player.file {
            self.scenes = State {
                show_rejected: self.scenes.show_rejected,
                by_travel: self.scenes.by_travel,
                ..Default::default()
            };
            return;
        }
        let Some(running) = &self.scenes.running else {
            return;
        };
        let messages: Vec<_> = running.rx.try_iter().collect();
        for message in messages {
            match message {
                Message::Event(Event::Progress(progress, stage)) => {
                    self.scenes.progress = progress;
                    self.scenes.stage = stage;
                }
                Message::Event(Event::Found(scene)) => {
                    self.scenes.scenes.push(scene);
                    self.scenes.textures.push(None);
                }
                Message::Event(Event::Checked {
                    index,
                    check,
                    preview,
                }) => {
                    if let Some(scene) = self.scenes.scenes.get_mut(index) {
                        scene.check = check;
                        if let Some(preview) = preview {
                            scene.preview = preview;
                            self.scenes.textures[index] = None;
                        }
                    }
                }
                Message::Done(result) => {
                    self.scenes.running = None;
                    match result {
                        Ok(_) => self.scenes.finished = true,
                        Err(e) if e == "cancelled" => {
                            // Unchecked scenes of a cancelled thorough scan were
                            // never stitched; show them as found.
                            for scene in &mut self.scenes.scenes {
                                if scene.check == Check::Pending {
                                    scene.check = Check::Unchecked;
                                }
                            }
                        }
                        Err(e) => self.scenes.error = Some(e),
                    }
                    break;
                }
            }
        }
    }

    /// Scene blocks for the timeline lane (`None` hides the lane).
    pub(super) fn scene_marks(&mut self, ctx: &egui::Context) -> Option<Vec<SceneMark>> {
        if self.scenes.scenes.is_empty() && self.scenes.running.is_none() {
            return None;
        }
        let shown: Vec<_> = self.scenes.shown().collect();
        Some(
            shown
                .into_iter()
                .map(|i| {
                    let texture = self.scenes.texture(ctx, i);
                    let scene = &self.scenes.scenes[i];
                    SceneMark {
                        index: i,
                        start: scene.start,
                        end: scene.end,
                        label: format!("{} {}", arrow(scene.direction), scene.direction),
                        state: state_of(&scene.check),
                        texture: (texture.id(), texture.size_vec2()),
                        selected: self.scenes.selected == Some(i),
                    }
                })
                .collect(),
        )
    }

    pub(super) fn select_scene(&mut self, i: usize, zoom: bool) {
        let Some(scene) = self.scenes.scenes.get(i) else {
            return;
        };
        let (start, end) = (scene.start, scene.end);
        self.scenes.selected = Some(i);
        self.player.seek(start, true);
        if self.settings.scene_panorama {
            self.player.set_pause(true);
            self.scenes.showing = Some(Showing {
                index: i,
                paused: false,
            });
        }
        if zoom {
            self.timeline.zoom_to(start, end, self.player.duration);
        }
    }

    pub(super) fn mark_scene(&mut self, i: usize) {
        if let Some(scene) = self.scenes.scenes.get(i) {
            let (start, end) = (scene.start, scene.end);
            self.scenes.selected = Some(i);
            self.set_range(start, end);
        }
    }

    pub(super) fn stitch_scene(&mut self, i: usize) {
        self.mark_scene(i);
        self.pending.push(Action::StitchSelection);
    }

    /// Go to the next (or previous) scene after the playhead.
    pub(super) fn step_scene(&mut self, forward: bool) {
        let t = self.player.time;
        let shown: Vec<_> = self.scenes.shown().collect();
        let target = if forward {
            shown
                .iter()
                .copied()
                .find(|&i| self.scenes.scenes[i].start > t + 0.01)
        } else {
            shown
                .iter()
                .rev()
                .copied()
                .find(|&i| self.scenes.scenes[i].start < t - 0.01)
        };
        match target {
            Some(i) => {
                self.select_scene(i, false);
                self.scenes.scroll = true;
            }
            None if shown.is_empty() => self.info(
                "No stitchable scenes found yet. Use Find stitchable scenes on the Stitch tab.",
            ),
            None => {}
        }
    }

    /// The selected scene's whole panorama over the player, so stepping through
    /// scenes shows what each would stitch to. Playing, seeking or Escape returns
    /// to the video; double-clicking it stitches the scene. Returns whether the
    /// panorama owns the viewer's clicks (they must not toggle playback).
    pub(super) fn scene_panorama_overlay(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        response: &egui::Response,
    ) -> bool {
        let Some(mut showing) = self.scenes.showing else {
            return false;
        };
        let Some(scene) = self.scenes.scenes.get(showing.index) else {
            self.scenes.showing = None;
            return false;
        };
        showing.paused |= self.player.paused;
        let frame = if self.player.fps > 0.0 {
            1.0 / self.player.fps
        } else {
            0.04
        };
        let moved = (self.player.time - scene.start).abs() > frame / 2.0;
        let escape = ui.memory(|m| m.focused().is_none())
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if moved || escape || (showing.paused && !self.player.paused) {
            self.scenes.showing = None;
            return false;
        }
        self.scenes.showing = Some(showing);
        if !self.player.paused {
            // Still pausing after the seek.
            return true;
        }
        let p = self.palette;
        let texture = self.scenes.texture(ui.ctx(), showing.index);
        let scene = &self.scenes.scenes[showing.index];
        let index = showing.index;
        let stitch_busy = self.stitch.progress().is_some();
        let detail = match &scene.check {
            Check::Passed { dimensions, .. } => {
                format!("Stitched · {} × {}", dimensions.0, dimensions.1)
            }
            Check::Failed(reason) => format!("Could not stitch: {reason}"),
            Check::Pending => "Rough preview · checking…".to_owned(),
            Check::Unchecked => "Rough preview from the search".to_owned(),
        };
        let title = format!(
            "{} {}  ·  {} – {}  ·  {:.1}× frame",
            arrow(scene.direction),
            scene.direction,
            fmt_time(scene.start),
            fmt_time(scene.end),
            1.0 + scene.travel
        );
        let mut action = None;
        let comparing = egui::Area::new(egui::Id::unique("scene_panorama_badge"))
            .fixed_pos(rect.left_top() + vec2(10.0, 10.0))
            .order(egui::Order::Middle)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .show(ui, |ui| {
                        ui.label(RichText::new(title).strong());
                        ui.weak(detail);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!stitch_busy, egui::Button::new("Stitch"))
                                .on_hover_text("Mark this scene as In/Out and stitch it")
                                .on_disabled_hover_text("A stitch is already running")
                                .clicked()
                            {
                                action = Some(true);
                            }
                            if ui
                                .button("Mark In/Out")
                                .on_hover_text("Mark this scene, to adjust it before stitching")
                                .clicked()
                            {
                                action = Some(false);
                            }
                            let held = ui
                                .button("Hold for video")
                                .on_hover_text("Shows the video frame while held")
                                .is_pointer_button_down_on();
                            if ui
                                .button(icon::CLOSE)
                                .on_hover_text("Back to the video (Esc)")
                                .clicked()
                            {
                                self.scenes.showing = None;
                            }
                            held
                        })
                        .inner
                    })
                    .inner
            })
            .inner;
        if response.double_clicked() && !stitch_busy {
            action = Some(true);
        }
        match action {
            Some(true) => self.stitch_scene(index),
            Some(false) => self.mark_scene(index),
            None => {}
        }
        if self.scenes.showing.is_none() {
            return false;
        }
        if comparing {
            return true;
        }
        if !stitch_busy {
            response
                .clone()
                .on_hover_text("Double-click to stitch this scene");
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, p.bg0);
        let size = fit(texture.size_vec2(), rect.size() - vec2(24.0, 24.0));
        let shown = egui::Rect::from_center_size(rect.center(), size);
        painter.image(
            texture.id(),
            shown,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        true
    }

    /// Home/End and Page Up/Down walk the list while the Stitch tab is open,
    /// in its current order. Returns the scene to select.
    fn scene_keys(&self, ctx: &egui::Context, order: &[usize]) -> Option<usize> {
        if order.is_empty() || ctx.egui_wants_keyboard_input() {
            return None;
        }
        let at = self
            .scenes
            .selected
            .and_then(|s| order.iter().position(|&i| i == s));
        let last = order.len() - 1;
        let key = |key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let to = if key(egui::Key::Home) {
            0
        } else if key(egui::Key::End) {
            last
        } else if key(egui::Key::PageDown) {
            at.map_or(0, |at| (at + 1).min(last))
        } else if key(egui::Key::PageUp) {
            at.map_or(0, |at| at.saturating_sub(1))
        } else {
            return None;
        };
        (at != Some(to)).then(|| order[to])
    }

    pub(super) fn scenes_ui(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        let ready = self.player.file.is_some() && self.tool_status.ffmpeg.is_ok();
        super::sidebar::heading(ui, "Find stitchable scenes");
        ui.weak("Search the whole video for camera pans that could be stitched.");
        ui.horizontal(|ui| {
            let thorough = &mut self.settings.scene_scan_thorough;
            ui.add_enabled_ui(self.scenes.running.is_none(), |ui| {
                ui.selectable_value(thorough, false, "Quick")
                    .on_hover_text("Find camera pans from motion alone. About a minute per episode; some results may not stitch.");
                ui.selectable_value(thorough, true, "Thorough")
                    .on_hover_text("Also stitch every pan found and list only those that succeed. Takes several minutes per episode.");
            });
        });
        if let Some(progress) = self.scenes.progress() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(self.scenes.stage);
            });
            ui.horizontal(|ui| {
                let bar = egui::ProgressBar::new(progress)
                    .show_percentage()
                    .desired_width(ui.available_width() - 70.0);
                ui.add(bar);
                if ui.button("Cancel").clicked() {
                    self.cancel_scene_scan();
                }
            });
        } else {
            let shortcut = self.settings.keymap.text(Action::FindScenes);
            let label = if shortcut.is_empty() {
                "Search whole video".to_owned()
            } else {
                format!("Search whole video   ({shortcut})")
            };
            if ui
                .add_enabled(
                    ready,
                    egui::Button::new(label).min_size(vec2(ui.available_width(), 28.0)),
                )
                .on_disabled_hover_text("Load a video first")
                .clicked()
            {
                self.pending.push(Action::FindScenes);
            }
        }
        if let Some(error) = &self.scenes.error {
            ui.colored_label(p.error, error);
        }
        if self.scenes.scenes.is_empty() {
            if self.scenes.finished {
                ui.weak("No camera pans found.");
            }
            return;
        }
        let shown = self.scenes.shown().count();
        let rejected = self.scenes.rejected();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let noun = if shown == 1 { "scene" } else { "scenes" };
            ui.label(RichText::new(format!("{shown} {noun}")).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("scene_sort")
                    .selected_text(if self.scenes.by_travel {
                        "Largest first"
                    } else {
                        "In order"
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.scenes.by_travel, false, "In order");
                        ui.selectable_value(&mut self.scenes.by_travel, true, "Largest first");
                    });
            });
        });
        if !self.scenes.thorough {
            ui.weak(
                "Found from motion alone; some may not stitch. A thorough search checks each one.",
            );
        }
        if rejected > 0 {
            ui.checkbox(
                &mut self.scenes.show_rejected,
                format!("Show {rejected} that could not be stitched"),
            );
        }
        if ui
            .checkbox(
                &mut self.settings.scene_panorama,
                "Show the panorama when selecting a scene",
            )
            .on_hover_text("Selecting a scene pauses and shows its whole panorama in the player")
            .changed()
            && !self.settings.scene_panorama
        {
            self.scenes.showing = None;
        }
        let prev = self.settings.keymap.text(Action::PrevScene);
        let next = self.settings.keymap.text(Action::NextScene);
        if !prev.is_empty() && !next.is_empty() {
            ui.weak(format!("{prev}/{next} go to the previous/next scene."));
        }
        ui.weak("Page Up/Down and Home/End step through this list.");
        let mut order: Vec<_> = self.scenes.shown().collect();
        if self.scenes.by_travel {
            order.sort_by(|&a, &b| {
                self.scenes.scenes[b]
                    .travel
                    .total_cmp(&self.scenes.scenes[a].travel)
            });
        }
        let mut select = self.scene_keys(ui.ctx(), &order);
        let mut mark = None;
        let mut stitch = None;
        let ctx = ui.ctx().clone();
        let stitch_busy = self.stitch.progress().is_some();
        for i in order {
            let texture = self.scenes.texture(&ctx, i);
            let selected = self.scenes.selected == Some(i);
            let scene = &self.scenes.scenes[i];
            let frame = egui::Frame::new()
                .fill(if selected { p.bg3 } else { p.bg2 })
                .stroke(if selected {
                    egui::Stroke::new(1.5, p.marker)
                } else {
                    egui::Stroke::NONE
                })
                .corner_radius(5)
                .inner_margin(6);
            // The row's own click sense is registered before its contents, so
            // the buttons inside it still take their clicks.
            let row = egui::UiBuilder::new().sense(egui::Sense::click());
            let response = ui
                .scope_builder(row, |ui| {
                    frame.show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        // Panoramas are wide: give them the row's full width.
                        let bound = vec2(ui.available_width(), 96.0);
                        let image = egui::Image::new(&texture)
                            .fit_to_exact_size(fit(texture.size_vec2(), bound));
                        ui.allocate_ui(bound, |ui| {
                            ui.centered_and_justified(|ui| {
                                ui.add(image).on_hover_ui(|ui| {
                                    ui.add(egui::Image::new(&texture).fit_to_exact_size(fit(
                                        texture.size_vec2(),
                                        vec2(640.0, 400.0),
                                    )));
                                });
                            });
                        });
                        ui.label(
                            RichText::new(format!(
                                "{} – {}",
                                fmt_time(scene.start),
                                fmt_time(scene.end)
                            ))
                            .monospace()
                            .size(11.0),
                        );
                        ui.label(format!(
                            "{} {} · {:.1} s · {:.1}× frame",
                            arrow(scene.direction),
                            scene.direction,
                            scene.end - scene.start,
                            1.0 + scene.travel
                        ));
                        scene_status(ui, p, &scene.check);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!stitch_busy, egui::Button::new("Stitch"))
                                .on_hover_text("Mark this scene as In/Out and stitch it")
                                .on_disabled_hover_text("A stitch is already running")
                                .clicked()
                            {
                                stitch = Some(i);
                            }
                            if ui
                                .button("Mark In/Out")
                                .on_hover_text("Mark this scene, to adjust it before stitching")
                                .clicked()
                            {
                                mark = Some(i);
                            }
                        });
                    })
                })
                .response;
            if response.clicked() {
                select = Some(i);
            }
            if selected && std::mem::take(&mut self.scenes.scroll) {
                response.scroll_to_me(Some(egui::Align::Center));
            }
        }
        if let Some(i) = select {
            self.select_scene(i, true);
            self.scenes.scroll = true;
        }
        if let Some(i) = mark {
            self.mark_scene(i);
        }
        if let Some(i) = stitch {
            self.stitch_scene(i);
        }
    }
}

fn scene_status(ui: &mut egui::Ui, p: Palette, check: &Check) {
    match check {
        Check::Unchecked => {}
        Check::Pending => {
            ui.weak("Waiting to be checked…");
        }
        Check::Passed {
            confidence,
            dimensions,
            frames,
        } => {
            ui.colored_label(
                p.ok,
                format!(
                    "{} {} × {} · {frames} frames · {:.0}%",
                    icon::CHECK,
                    dimensions.0,
                    dimensions.1,
                    confidence * 100.0
                ),
            )
            .on_hover_text("Stitched successfully: output size, frames used and confidence");
        }
        Check::Failed(reason) => {
            ui.colored_label(p.error, format!("{} Could not be stitched", icon::X_CIRCLE))
                .on_hover_text(reason);
        }
    }
}

/// `size` scaled to fit inside `bound`, keeping its aspect.
fn fit(size: egui::Vec2, bound: egui::Vec2) -> egui::Vec2 {
    let k = (bound.x / size.x.max(1.0)).min(bound.y / size.y.max(1.0));
    size * k
}
