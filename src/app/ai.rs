//! AI models. The AI tab runs installed models, each with its own settings, and previews the
//! result on the paused frame. Options → AI models installs and removes them and picks the
//! device.
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crossbeam_channel::Receiver;
use eframe::egui::{self, Color32, RichText, vec2};

use super::{
    App, JobState, OptionsPage,
    settings_ui::{Setting, code, group, row},
    sidebar::heading,
};
use crate::{
    export::{
        ClipJob, ExportJob,
        infer::{
            Backend, Fill, Input, Job, MatteOptions, ModelOptions, RangeOutput, SourceKind,
            TaskOptions,
        },
    },
    fonts::icon,
    keymap::Action,
    models::{
        CATALOG, ModelSpec, Task,
        store::{self, InstallJob, Source, Status},
    },
    tracks::TrackKind,
    util::{expand_template, human_size},
};

/// What a run makes of its result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AiOutput {
    /// A PNG (or a range's video / frames) in the output folder.
    Save,
    /// The result on the clipboard.
    Copy,
    /// A layered PSD: the source with the matte as its layer mask.
    Psd,
}

/// What `weebshot-infer probe` reported, or why it couldn't run.
type Probe = Result<Helper, String>;

struct Helper {
    /// The helper was built with WebGPU.
    webgpu: bool,
    /// The GPU WebGPU would use: its name and kind (`discrete`, `integrated`, `software`, …).
    gpu: Option<(String, String)>,
}

pub(super) struct State {
    probe_rx: Option<Receiver<Probe>>,
    probe: Option<Probe>,
    /// Queue job ids of model installs, by model id.
    installs: Vec<(&'static str, u64)>,
    preview: Option<Preview>,
    /// Show the preview over the video, not only in the AI tab.
    preview_in_player: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            probe_rx: None,
            probe: None,
            installs: Vec::new(),
            preview: None,
            preview_in_player: true,
        }
    }
}

/// The selected model's result on the paused frame. It follows the frame and the model while
/// it is open; output settings such as the background are drawn live, without re-running.
#[derive(Default)]
struct Preview {
    shown: Option<(Subject, egui::TextureHandle)>,
    /// The last subject a run started for, even if it failed, so a failure doesn't loop.
    tried: Option<Subject>,
    running: Option<Running>,
    error: Option<String>,
}

struct Running {
    rx: Receiver<Result<image::RgbaImage, String>>,
    cancel: Arc<AtomicBool>,
    subject: Subject,
}

/// What a preview is of.
#[derive(Clone, PartialEq)]
struct Subject {
    model: &'static str,
    video: PathBuf,
    time: f64,
}

fn probe_helper(ctx: egui::Context) -> Receiver<Probe> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        let helper = crate::models::helper();
        let mut cmd = std::process::Command::new(&helper);
        cmd.arg("probe").stdin(std::process::Stdio::null());
        crate::export::hide_console(&mut cmd);
        let result = match cmd.output() {
            Err(e) => Err(format!("{} not found ({e})", helper.display())),
            Ok(out) if !out.status.success() => Err(format!(
                "{} failed: {}",
                helper.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Ok(out) => serde_json::from_slice::<serde_json::Value>(&out.stdout)
                .map_err(|e| format!("unexpected probe output: {e}"))
                .map(|v| Helper {
                    webgpu: v["backends"]
                        .as_array()
                        .is_some_and(|b| b.iter().any(|b| b == "webgpu")),
                    gpu: v["gpu"]["name"].as_str().map(|name| {
                        let kind = v["gpu"]["type"].as_str().unwrap_or("unknown");
                        (name.to_owned(), kind.to_owned())
                    }),
                }),
        };
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    rx
}

impl Task {
    /// File name suffix for results.
    fn suffix(self) -> &'static str {
        match self {
            Task::Matte => "cutout",
        }
    }

    /// The Run button's label.
    fn action(self) -> &'static str {
        match self {
            Task::Matte => "Remove Background",
        }
    }
}

/// Fit `size` into `rect`, centred.
fn fit(rect: egui::Rect, size: egui::Vec2) -> egui::Rect {
    let scale = (rect.width() / size.x).min(rect.height() / size.y);
    egui::Rect::from_center_size(rect.center(), size * scale)
}

/// Draw a result over its background: a solid colour, or a checkerboard for transparency.
fn paint_result(
    painter: &egui::Painter,
    rect: egui::Rect,
    texture: &egui::TextureHandle,
    background: Option<Color32>,
) {
    match background {
        Some(colour) => {
            painter.rect_filled(rect, 0.0, colour);
        }
        None => {
            const CELL: f32 = 12.0;
            painter.rect_filled(rect, 0.0, Color32::from_gray(96));
            let (cols, rows) = (
                (rect.width() / CELL).ceil() as usize,
                (rect.height() / CELL).ceil() as usize,
            );
            for y in 0..rows {
                for x in (y % 2..cols).step_by(2) {
                    let min = rect.min + vec2(x as f32, y as f32) * CELL;
                    let cell = egui::Rect::from_min_size(min, vec2(CELL, CELL)).intersect(rect);
                    painter.rect_filled(cell, 0.0, Color32::from_gray(140));
                }
            }
        }
    }
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    painter.image(texture.id(), rect, uv, Color32::WHITE);
}

impl App {
    fn models_root(&self) -> PathBuf {
        store::root(self.settings.models_dir.as_deref())
    }

    fn installed_models(&self) -> Vec<&'static ModelSpec> {
        let root = self.models_root();
        CATALOG
            .iter()
            .copied()
            .filter(|s| store::status(&root, s) == Status::Installed)
            .collect()
    }

    /// The model selected in the AI tab, if it is installed.
    fn selected_model(&self) -> Option<&'static ModelSpec> {
        let spec = crate::models::catalog::get(&self.settings.ai.model)?;
        (store::status(&self.models_root(), spec) == Status::Installed).then_some(spec)
    }

    fn open_models_page(&mut self) {
        self.ui.options_page = OptionsPage::Ai;
        self.ui.settings_ui.query.clear();
        self.ui.show_options = true;
    }

    /// Start the helper probe once, and pick up its answer.
    fn poll_ai_probe(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.ai.probe_rx
            && let Ok(result) = rx.try_recv()
        {
            if let Err(e) = &result {
                crate::log::warn("AI", e.clone());
            }
            self.ai.probe = Some(result);
            self.ai.probe_rx = None;
        }
        if self.ai.probe.is_none() && self.ai.probe_rx.is_none() {
            self.ai.probe_rx = Some(probe_helper(ctx.clone()));
        }
    }

    /// The running or queued install of `spec`: its progress and stage.
    fn install_progress(&self, spec: &ModelSpec) -> Option<(f32, Option<&'static str>)> {
        let id = self.ai.installs.iter().find(|(m, _)| *m == spec.id)?.1;
        let job = self.jobs.iter().find(|j| j.id == id)?;
        match job.state {
            JobState::Queued => Some((0.0, None)),
            JobState::Running { stage, .. } => Some((job.progress, Some(stage))),
            _ => None,
        }
    }

    fn install_model(&mut self, spec: &'static ModelSpec, source: Source) {
        let job = InstallJob {
            spec,
            root: self.models_root(),
            source,
        };
        let id = self.submit(ExportJob::InstallModel(job));
        self.ai.installs.retain(|(m, _)| *m != spec.id);
        self.ai.installs.push((spec.id, id));
    }

    /// One catalog entry: what it is, its licence, and Install / Remove with progress.
    fn model_card(&mut self, ui: &mut egui::Ui, spec: &'static ModelSpec) {
        let root = self.models_root();
        let status = store::status(&root, spec);
        let busy = self.jobs_active() > 0;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(spec.name).strong());
                ui.weak(spec.task.label());
            });
            ui.label(spec.summary);
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("{} download ·", human_size(spec.download_size())));
                ui.hyperlink_to(RichText::new(spec.license).weak(), spec.homepage);
            });
            if let Some((progress, stage)) = self.install_progress(spec) {
                ui.add(
                    egui::ProgressBar::new(progress)
                        .text(stage.unwrap_or("Queued"))
                        .desired_height(16.0),
                );
                return;
            }
            ui.horizontal(|ui| match status {
                Status::Installed => {
                    ui.label(
                        RichText::new(format!("{} Installed", icon::CHECK)).color(self.palette.ok),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(format!("{} Remove", icon::TRASH)),
                            )
                            .on_disabled_hover_text("Wait for the queue to finish")
                            .clicked()
                        {
                            self.close_ai_preview();
                            match store::remove(&root, spec) {
                                Ok(()) => self.info(format!("Removed {}", spec.name)),
                                Err(e) => self.error(format!("{e:#}")),
                            }
                        }
                    });
                }
                Status::NotInstalled | Status::Damaged => {
                    if status == Status::Damaged {
                        ui.label(
                            RichText::new(format!("{} Incomplete", icon::WARNING))
                                .color(self.palette.warn),
                        );
                    }
                    if ui
                        .button(format!("{} Install", icon::DOWNLOAD))
                        .on_hover_text(format!("Download into {}", root.display()))
                        .clicked()
                    {
                        self.install_model(spec, Source::Download);
                    }
                    if ui
                        .button(format!("{} From folder…", icon::FOLDER_OPEN))
                        .on_hover_text("Install from a folder that already holds the model files")
                        .clicked()
                        && let Some(dir) = self.file_dialog.clone().pick_folder()
                    {
                        self.install_model(spec, Source::Folder(dir));
                    }
                }
            });
        });
    }

    /// Where models run, as found by the helper probe.
    fn device_status(&self, ui: &mut egui::Ui) {
        match &self.ai.probe {
            None => {
                ui.weak("Checking the AI helper…");
            }
            Some(Ok(helper)) => {
                ui.weak(match &helper.gpu {
                    _ if !helper.webgpu => "This build runs models on the CPU only.".to_owned(),
                    Some((name, kind)) if kind != "software" => format!("GPU: {name}"),
                    Some(_) => {
                        "Only a software GPU was found, so models run on the CPU.".to_owned()
                    }
                    None => "No usable GPU was found, so models run on the CPU.".to_owned(),
                });
            }
            Some(Err(_)) => {
                ui.label(
                    RichText::new(format!(
                        "{} The AI helper (weebshot-infer) is missing. Use a packaged build.",
                        icon::WARNING
                    ))
                    .color(self.palette.error),
                );
            }
        }
    }

    /// Options → AI models.
    pub(super) fn ai_models_page(&mut self, ui: &mut egui::Ui) {
        self.poll_ai_probe(ui.ctx());
        group(ui, "Models");
        row(ui, Setting::Models, |ui| {
            ui.label(
                RichText::new(
                    "Models run on this computer; nothing is uploaded. Installed models appear \
                     in the AI tab.",
                )
                .weak(),
            );
            for &spec in CATALOG {
                self.model_card(ui, spec);
            }
        });
        group(ui, "Device");
        row(ui, Setting::AiDevice, |ui| {
            ui.horizontal(|ui| {
                ui.label("Run models on");
                let backend = &mut self.settings.ai.backend;
                egui::ComboBox::from_id_salt("ai_backend")
                    .selected_text(backend.label())
                    .show_ui(ui, |ui| {
                        for &choice in Backend::ALL {
                            ui.selectable_value(backend, choice, choice.label());
                        }
                    });
            });
            ui.label(
                RichText::new(
                    "Auto uses the GPU and falls back to the CPU, also when the only GPU is a \
                     slow software renderer.",
                )
                .weak(),
            );
            self.device_status(ui);
        });
        group(ui, "Storage");
        row(ui, Setting::ModelsFolder, |ui| {
            let root = self.models_root();
            code(
                ui,
                Setting::ModelsFolder.meta().label,
                &root.display().to_string(),
            );
            let busy = self.jobs_active() > 0;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Choose folder…"))
                    .on_disabled_hover_text("Wait for the queue to finish")
                    .clicked()
                    && let Some(dir) = self.file_dialog.clone().pick_folder()
                {
                    self.close_ai_preview();
                    self.settings.models_dir = Some(dir);
                }
                if ui
                    .add_enabled(
                        !busy && self.settings.models_dir.is_some(),
                        egui::Button::new("Default"),
                    )
                    .clicked()
                {
                    self.close_ai_preview();
                    self.settings.models_dir = None;
                }
            });
            ui.label(RichText::new("Models already installed elsewhere aren't moved.").weak());
        });
    }

    /// The AI tab.
    pub(super) fn ai_tab(&mut self, ui: &mut egui::Ui) {
        self.poll_ai_probe(ui.ctx());
        let installed = self.installed_models();
        ui.horizontal(|ui| {
            heading(ui, "Model");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button(format!("{} Manage models…", icon::GEAR))
                    .on_hover_text("Install or remove models, choose the device (Options)")
                    .clicked()
                {
                    self.open_models_page();
                }
            });
        });
        if matches!(self.ai.probe, Some(Err(_))) {
            self.device_status(ui);
        }
        if installed.is_empty() {
            ui.label("No models are installed yet.");
            for &spec in CATALOG.iter().take(3) {
                self.model_card(ui, spec);
            }
            return;
        }
        if !installed.iter().any(|s| s.id == self.settings.ai.model) {
            self.settings.ai.model = installed[0].id.into();
        }
        self.model_picker(ui, &installed);
        let spec = *installed
            .iter()
            .find(|s| s.id == self.settings.ai.model)
            .expect("the selection is installed");

        ui.separator();
        heading(ui, spec.task.label());
        let has_stitch = self.stitch_for_ai().is_some();
        let has_range = self.player.file.is_some() && self.has_range();
        let image = self.is_image();
        let options = self.settings.ai.model_mut(spec);
        ui.horizontal_wrapped(|ui| {
            ui.weak("Source");
            ui.selectable_value(
                &mut options.source,
                SourceKind::Frame,
                if image { "Image" } else { "Current frame" },
            );
            if !image {
                ui.add_enabled_ui(has_range, |ui| {
                    ui.selectable_value(&mut options.source, SourceKind::Range, "In→Out")
                        .on_hover_text("Every frame of the marked range")
                        .on_disabled_hover_text("Set In/Out on the timeline first (I / O)");
                });
            }
            ui.add_enabled_ui(has_stitch, |ui| {
                ui.selectable_value(&mut options.source, SourceKind::Stitch, "Stitch result")
                    .on_disabled_hover_text("Stitch something first (Stitch tab)");
            });
        });
        if (options.source == SourceKind::Stitch && !has_stitch)
            || (options.source == SourceKind::Range && !has_range)
        {
            options.source = SourceKind::Frame;
        }
        let range = options.source == SourceKind::Range;
        if range {
            ui.horizontal_wrapped(|ui| {
                ui.weak("Output");
                for &format in RangeOutput::ALL {
                    ui.selectable_value(&mut options.range_output, format, format.label());
                }
            });
        }
        let frames_out = options.range_output == RangeOutput::Frames;
        match &mut options.task {
            TaskOptions::Matte(matte) => matte_ui(ui, matte, !range || frames_out),
        }
        if range {
            let format = self.settings.ai.model_mut(spec).range_output;
            if let Ok(job) = self.ai_range_frames(format) {
                let frames = job.frame_count();
                ui.weak(format!(
                    "{frames} frames. Expect about a second per frame on a GPU, several on a CPU."
                ));
            }
        }

        ui.separator();
        self.output_ui(ui);
        ui.add_space(5.0);
        let source = self.settings.ai.model_mut(spec).source;
        let helper_ok = matches!(self.ai.probe, Some(Ok(_)));
        let ready = helper_ok
            && match source {
                SourceKind::Frame => self.player.file.is_some(),
                SourceKind::Range => has_range && self.tool_status.ffmpeg.is_ok(),
                SourceKind::Stitch => has_stitch,
            };
        let can_copy = ready && source != SourceKind::Range;
        let can_preview = helper_ok && self.player.file.is_some();
        let previewing = self.ai.preview.is_some();
        ui.horizontal(|ui| {
            let shortcut = self.settings.keymap.text(Action::AiPreview);
            if ui
                .add_enabled(
                    can_preview,
                    egui::Button::selectable(previewing, format!("{} Preview", icon::EYE))
                        .min_size(vec2(0.0, 28.0)),
                )
                .on_hover_text(format!(
                    "Try the model on the paused frame without saving anything ({shortcut})"
                ))
                .on_disabled_hover_text("Open a video first")
                .clicked()
            {
                self.pending.push(Action::AiPreview);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let shortcut = self.settings.keymap.text(Action::AiPsd);
                if spec.task == Task::Matte
                    && ui
                        .add_enabled(
                            can_copy,
                            egui::Button::new(format!("{} PSD", icon::LAYERS))
                                .min_size(vec2(0.0, 28.0)),
                        )
                        .on_hover_text(format!(
                            "Save a layered PSD: the untouched image with the mask as its layer \
                             mask, so edges can be fixed by painting the mask ({shortcut})"
                        ))
                        .on_disabled_hover_text("PSD export is for a single frame or a stitch")
                        .clicked()
                {
                    self.pending.push(Action::AiPsd);
                }
                let shortcut = self.settings.keymap.text(Action::AiCopy);
                if ui
                    .add_enabled(
                        can_copy,
                        egui::Button::new(format!("{} Copy", icon::CLIPBOARD))
                            .min_size(vec2(0.0, 28.0)),
                    )
                    .on_hover_text(format!("Run and copy the result ({shortcut})"))
                    .on_disabled_hover_text("Ranges are saved to a file or folder")
                    .clicked()
                {
                    self.pending.push(Action::AiCopy);
                }
                self.primary_action(ui, Action::AiRun, spec.task.action(), ready);
            });
        });
        if self.ai.preview.is_some() {
            self.preview_panel(ui);
        }
    }

    /// Installed models: a row of tabs while they fit, a drop-down when there are many.
    fn model_picker(&mut self, ui: &mut egui::Ui, installed: &[&'static ModelSpec]) {
        let before = self.settings.ai.model.clone();
        let selected = &mut self.settings.ai.model;
        if installed.len() <= 4 {
            ui.horizontal_wrapped(|ui| {
                for spec in installed {
                    ui.selectable_value(selected, spec.id.into(), spec.name)
                        .on_hover_text(spec.summary);
                }
            });
        } else {
            egui::ComboBox::from_id_salt("ai_model")
                .width(ui.available_width())
                .selected_text(
                    installed
                        .iter()
                        .find(|s| s.id == *selected)
                        .map_or("", |s| s.name),
                )
                .show_ui(ui, |ui| {
                    for spec in installed {
                        ui.selectable_value(selected, spec.id.into(), spec.name)
                            .on_hover_text(spec.summary);
                    }
                });
        }
        if *selected != before
            && let Some(preview) = &mut self.ai.preview
        {
            // The preview follows the model: show nothing stale while the new one runs.
            preview.shown = None;
            preview.error = None;
        }
    }

    /// The preview in the AI tab: the result, its status, and whether it covers the video.
    fn preview_panel(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal(|ui| {
            heading(ui, "Preview");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("×")
                    .on_hover_text("Close the preview")
                    .clicked()
                {
                    self.close_ai_preview();
                }
                ui.checkbox(&mut self.ai.preview_in_player, "In player")
                    .on_hover_text("Also show the preview over the video");
            });
        });
        let background = self.preview_background();
        let current = self.preview_subject();
        let Some(preview) = &self.ai.preview else {
            return;
        };
        if let Some(error) = &preview.error {
            ui.label(RichText::new(format!("{} {error}", icon::WARNING)).color(self.palette.error));
        }
        if let Some((subject, texture)) = &preview.shown {
            let width = ui.available_width();
            let size = texture.size_vec2();
            let height = (width * size.y / size.x).min(260.0);
            let (rect, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
            let shown = fit(rect, size);
            paint_result(ui.painter(), shown, texture, background);
            if current.as_ref() != Some(subject) {
                ui.painter()
                    .rect_filled(shown, 0.0, Color32::from_black_alpha(120));
            }
        }
        if preview.running.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Running the model…");
            });
        } else if !self.player.paused {
            ui.weak("Pause to preview the current frame.");
        } else {
            ui.weak("Follows the frame while paused. Background changes show instantly.");
        }
    }

    /// The selected model's background as the viewer should draw it behind a preview.
    fn preview_background(&mut self) -> Option<Color32> {
        let spec = self.selected_model()?;
        match &self.settings.ai.model_mut(spec).task {
            TaskOptions::Matte(MatteOptions {
                fill: Fill::Color([r, g, b]),
                ..
            }) => Some(Color32::from_rgb(*r, *g, *b)),
            TaskOptions::Matte(_) => None,
        }
    }

    /// What a preview would show right now: the selected model on the current frame.
    fn preview_subject(&self) -> Option<Subject> {
        Some(Subject {
            model: self.selected_model()?.id,
            video: self.player.file.clone()?,
            time: self.player.time,
        })
    }

    /// Ctrl+B and the Preview button: open the preview on the current frame, or close it.
    pub(super) fn toggle_ai_preview(&mut self, ctx: &egui::Context) {
        if self.ai.preview.is_some() {
            return self.close_ai_preview();
        }
        if self.player.file.is_none() {
            return self.error("Open a video first");
        }
        if self.selected_model().is_none() {
            return self.error("Install a model first (AI tab)");
        }
        self.ai.preview = Some(Preview::default());
        if !self.player.paused {
            self.pending.push(Action::PlayPause);
        }
        self.poll_ai_preview(ctx);
    }

    fn close_ai_preview(&mut self) {
        if let Some(running) = self.ai.preview.take().and_then(|p| p.running) {
            running.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Every frame: pick up a finished preview, and start one for the paused frame or a newly
    /// selected model.
    pub(super) fn poll_ai_preview(&mut self, ctx: &egui::Context) {
        let Some(preview) = &mut self.ai.preview else {
            return;
        };
        if let Some(running) = &preview.running
            && let Ok(result) = running.rx.try_recv()
        {
            let subject = running.subject.clone();
            preview.running = None;
            match result {
                Ok(image) => {
                    let size = [image.width() as usize, image.height() as usize];
                    let image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
                    let texture =
                        ctx.load_texture("ai_preview", image, egui::TextureOptions::LINEAR);
                    preview.shown = Some((subject, texture));
                    preview.error = None;
                }
                Err(e) => preview.error = Some(e),
            }
        }
        let busy = preview.running.is_some();
        let tried = preview.tried.clone();
        // Wait until the frame on screen is the one the subject names: a capture during a load
        // or seek would get the previous frame, labelled with the new file or time.
        if busy || !self.player.paused || !self.player.settled() {
            return;
        }
        let Some(subject) = self.preview_subject() else {
            return;
        };
        if tried.as_ref() != Some(&subject) {
            self.start_ai_preview(subject, ctx);
        }
    }

    fn start_ai_preview(&mut self, subject: Subject, ctx: &egui::Context) {
        let Some(spec) = crate::models::catalog::get(subject.model) else {
            return;
        };
        let backend = self.settings.ai.backend;
        let root = self.models_root();
        let helper_ok = matches!(self.ai.probe, Some(Ok(_)));
        // The subject, not the subtitles, as for a real run.
        let captured = if helper_ok {
            self.capture_frame(false)
        } else {
            Err("The AI helper (weebshot-infer) is missing".into())
        };
        let id = self.next_job_id;
        self.next_job_id += 1;
        let tools = self.tools.clone();
        let Some(preview) = &mut self.ai.preview else {
            return;
        };
        preview.tried = Some(subject.clone());
        let (video, frame) = match captured {
            Ok(captured) => captured,
            Err(e) => {
                preview.error = Some(e);
                return;
            }
        };
        let job = Job {
            spec,
            model_dir: store::dir(&root, spec),
            source_video: video,
            input: Input::Frame(frame),
            // Drawn by the viewer instead, so background changes need no new run.
            fill: Fill::Transparent,
            mask: false,
            psd: false,
            backend,
            output: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (flag, ctx) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = job.preview(&tools, id, &flag).map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        preview.running = Some(Running {
            rx,
            cancel,
            subject,
        });
    }

    /// The preview over the video, while paused on the frame it shows.
    pub(super) fn ai_preview_overlay(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        if !self.ai.preview_in_player || !self.player.paused {
            return;
        }
        let current = self.preview_subject();
        let background = self.preview_background();
        let Some(preview) = &self.ai.preview else {
            return;
        };
        let name = current
            .as_ref()
            .and_then(|s| crate::models::catalog::get(s.model))
            .map_or("", |s| s.name);
        let badge = |ui: &mut egui::Ui, text: String| {
            let pos = rect.left_top() + vec2(10.0, 10.0);
            egui::Area::new(egui::Id::unique("ai_preview_badge"))
                .fixed_pos(pos)
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style())
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(text);
                                ui.small_button("Hold to compare")
                                    .on_hover_text("Shows the original frame while held")
                                    .is_pointer_button_down_on()
                            })
                            .inner
                        })
                        .inner
                })
                .inner
        };
        match &preview.shown {
            Some((subject, texture)) if current.as_ref() == Some(subject) => {
                let comparing = badge(ui, format!("{} Preview · {name}", icon::EYE));
                if !comparing {
                    paint_result(
                        ui.painter(),
                        fit(rect, texture.size_vec2()),
                        texture,
                        background,
                    );
                }
            }
            _ if preview.running.is_some() => {
                badge(ui, format!("{} Previewing {name}…", icon::EYE));
            }
            _ => {}
        }
    }

    /// Queue the selected model on its selected source.
    pub(super) fn run_ai(&mut self, mode: AiOutput) {
        let copy = mode == AiOutput::Copy;
        let psd = mode == AiOutput::Psd;
        let ext = if psd { "psd" } else { "png" };
        let Some(spec) = crate::models::catalog::get(&self.settings.ai.model) else {
            return self.error("Choose a model in the AI tab");
        };
        let root = self.models_root();
        if store::status(&root, spec) != Status::Installed {
            return self.error(format!(
                "Install {} first (AI tab → Manage models)",
                spec.name
            ));
        }
        let backend = self.settings.ai.backend;
        let options: ModelOptions = self.settings.ai.model_mut(spec).clone();
        let suffix = spec.task.suffix();
        let (input, source_video, output) = match options.source {
            SourceKind::Frame => {
                let Some(dir) = self.out_dir() else {
                    return self.error("Open a video first");
                };
                // The subject, not the subtitles: matting works on the clean frame.
                let (video, frame) = match self.capture_frame(false) {
                    Ok(captured) => captured,
                    Err(e) => return self.error(e),
                };
                let base = self.still_base();
                let output =
                    (!copy).then(|| self.available_output(&dir, &format!("{base}_{suffix}"), ext));
                (Input::Frame(frame), video, output)
            }
            SourceKind::Range => {
                if copy {
                    return self
                        .error("Ranges are saved to a file or folder; they can't be copied");
                }
                if psd {
                    return self.error("PSD export is for a single frame or a stitch");
                }
                let Some(dir) = self.out_dir() else {
                    return self.error("Open a video first");
                };
                if self.tool_status.ffmpeg.is_err() {
                    return self.error("ffmpeg not found — see Options → Export");
                }
                let format = options.range_output;
                let frames = match self.ai_range_frames(format) {
                    Ok(job) => job,
                    Err(e) => return self.error(e),
                };
                let stem = expand_template(&self.settings.clip_template, &self.template_vars(&[]));
                let output = self.available_output(
                    &dir,
                    &format!("{stem}_{suffix}"),
                    format.ext().unwrap_or(""),
                );
                let video = frames.input.clone();
                (
                    Input::Range {
                        frames: Box::new(frames),
                        format,
                    },
                    video,
                    Some(output),
                )
            }
            SourceKind::Stitch => {
                let Some((artifact, video, dir, base)) = self.stitch_for_ai() else {
                    return self.error("Finish a stitch first");
                };
                let output =
                    (!copy).then(|| self.available_output(&dir, &format!("{base}_{suffix}"), ext));
                (Input::Image(artifact), video, output)
            }
        };
        let (fill, mask) = match &options.task {
            TaskOptions::Matte(matte) => (matte.fill, matte.mask),
        };
        self.submit(ExportJob::Infer(Job {
            spec,
            model_dir: store::dir(&root, spec),
            source_video,
            input,
            fill,
            mask: mask
                && !psd
                && (options.source != SourceKind::Range
                    || options.range_output == RangeOutput::Frames),
            psd,
            backend,
            output,
        }));
        self.info(format!("{} queued — see the Queue tab", spec.task.label()));
    }

    /// The PNG frames job that decodes the In→Out range for a model: clean frames (no
    /// subtitles), sampled and sized for what `format` becomes.
    fn ai_range_frames(&self, format: RangeOutput) -> Result<ClipJob, String> {
        let input = self.player.file.clone().ok_or("Open a video first")?;
        if !self.has_range() {
            return Err("Set an In and/or Out point first (I / O)".into());
        }
        let (start, end) = self.clip_range();
        if end - start < 0.05 {
            return Err("The In→Out range is empty".into());
        }
        let audio = self
            .player
            .current(TrackKind::Audio)
            .and_then(|t| t.ff_index);
        let crop = if self.settings.clip_crop {
            self.view_crop()
        } else {
            None
        };
        Ok(crate::export::infer::range_frames(
            &self.settings,
            input,
            (start, end),
            self.player.fps,
            self.player.video_height,
            audio,
            crop,
            format,
        ))
    }
}

/// Background removal's own options.
fn matte_ui(ui: &mut egui::Ui, matte: &mut MatteOptions, mask_possible: bool) {
    ui.horizontal(|ui| {
        ui.weak("Background");
        let mut solid = matches!(matte.fill, Fill::Color(_));
        ui.selectable_value(&mut solid, false, "Transparent");
        ui.selectable_value(&mut solid, true, "Colour");
        if solid {
            egui::color_picker::color_edit_button_srgb(ui, &mut matte.color);
            matte.fill = Fill::Color(matte.color);
        } else {
            matte.fill = Fill::Transparent;
        }
    });
    ui.add_enabled_ui(mask_possible, |ui| {
        ui.checkbox(&mut matte.mask, "Also save the mask")
            .on_hover_text("Greyscale PNGs next to the result (_mask)")
            .on_disabled_hover_text("Masks are saved with PNG frames only; WebM keeps alpha");
    });
}
