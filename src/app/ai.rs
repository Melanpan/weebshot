//! The AI tab: install optional models and run them on the current frame or a stitch.
use std::path::PathBuf;

use crossbeam_channel::Receiver;
use eframe::egui::{self, RichText, vec2};

use super::{App, JobState, sidebar::heading};
use crate::{
    export::{
        ClipFormat, ClipJob, ExportJob,
        infer::{Backend, Fill, Input, Job, RangeOutput, SourceKind},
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

/// What `weebshot-infer probe` reported: its backends, or why it couldn't run.
type Probe = Result<Vec<String>, String>;

#[derive(Default)]
pub(super) struct State {
    probe_rx: Option<Receiver<Probe>>,
    probe: Option<Probe>,
    /// Queue job ids of model installs, by model id.
    installs: Vec<(&'static str, u64)>,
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
                .map(|v| {
                    v["backends"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|b| b.as_str().map(str::to_owned))
                        .collect()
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
}

impl App {
    fn models_root(&self) -> PathBuf {
        store::root(self.settings.models_dir.as_deref())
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

    pub(super) fn ai_tab(&mut self, ui: &mut egui::Ui) {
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
            self.ai.probe_rx = Some(probe_helper(ui.ctx().clone()));
        }

        heading(ui, "Models");
        let root = self.models_root();
        let busy = self.jobs_active() > 0;
        for &spec in CATALOG {
            let status = store::status(&root, spec);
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
                            RichText::new(format!("{} Installed", icon::CHECK))
                                .color(self.palette.ok),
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
                            .on_hover_text(
                                "Install from a folder that already holds the model files",
                            )
                            .clicked()
                            && let Some(dir) = self.file_dialog.clone().pick_folder()
                        {
                            self.install_model(spec, Source::Folder(dir));
                        }
                    }
                });
            });
        }
        match &self.ai.probe {
            None => {
                ui.weak("Checking the AI helper…");
            }
            Some(Ok(backends)) => {
                let gpu = backends.iter().any(|b| b == "webgpu");
                ui.weak(if gpu {
                    "Runs on the GPU (WebGPU) when available, otherwise on the CPU."
                } else {
                    "This build runs models on the CPU only."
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

        ui.separator();
        heading(ui, "Run");
        let installed: Vec<&'static ModelSpec> = CATALOG
            .iter()
            .copied()
            .filter(|s| store::status(&root, s) == Status::Installed)
            .collect();
        if installed.is_empty() {
            ui.weak("Install a model above to use it.");
            return;
        }
        if !installed.iter().any(|s| s.id == self.settings.ai.model) {
            self.settings.ai.model = installed[0].id.into();
        }
        let ai = &mut self.settings.ai;
        ui.horizontal(|ui| {
            ui.weak("Model");
            egui::ComboBox::from_id_salt("ai_model")
                .width(ui.available_width())
                .selected_text(
                    installed
                        .iter()
                        .find(|s| s.id == ai.model)
                        .map_or("", |s| s.name),
                )
                .show_ui(ui, |ui| {
                    for spec in &installed {
                        ui.selectable_value(&mut ai.model, spec.id.into(), spec.name);
                    }
                });
        });
        let has_stitch = self.stitch_for_ai().is_some();
        let has_range = self.player.file.is_some() && self.has_range();
        let ai = &mut self.settings.ai;
        ui.horizontal_wrapped(|ui| {
            ui.weak("Source");
            ui.selectable_value(&mut ai.source, SourceKind::Frame, "Current frame");
            ui.add_enabled_ui(has_range, |ui| {
                ui.selectable_value(&mut ai.source, SourceKind::Range, "In→Out")
                    .on_hover_text("Every frame of the marked range")
                    .on_disabled_hover_text("Set In/Out on the timeline first (I / O)");
            });
            ui.add_enabled_ui(has_stitch, |ui| {
                ui.selectable_value(&mut ai.source, SourceKind::Stitch, "Stitch result")
                    .on_disabled_hover_text("Stitch something first (Stitch tab)");
            });
        });
        if (ai.source == SourceKind::Stitch && !has_stitch)
            || (ai.source == SourceKind::Range && !has_range)
        {
            ai.source = SourceKind::Frame;
        }
        if ai.source == SourceKind::Range {
            ui.horizontal(|ui| {
                ui.weak("Output");
                for &format in RangeOutput::ALL {
                    ui.selectable_value(&mut ai.range_output, format, format.label());
                }
            });
            let format = ai.range_output;
            if let Ok(job) = self.ai_range_frames(format) {
                let frames = job.frame_count();
                ui.weak(format!(
                    "{frames} frames. Expect about a second per frame on a GPU, several on a CPU."
                ));
            }
        }
        let ai = &mut self.settings.ai;
        ui.horizontal(|ui| {
            ui.weak("Background");
            let mut solid = matches!(ai.fill, Fill::Color(_));
            ui.selectable_value(&mut solid, false, "Transparent");
            ui.selectable_value(&mut solid, true, "Colour");
            if solid {
                egui::color_picker::color_edit_button_srgb(ui, &mut ai.color);
                ai.fill = Fill::Color(ai.color);
            } else {
                ai.fill = Fill::Transparent;
            }
        });
        let mask_possible =
            ai.source != SourceKind::Range || ai.range_output == RangeOutput::Frames;
        ui.add_enabled_ui(mask_possible, |ui| {
            ui.checkbox(&mut ai.mask, "Also save the mask")
                .on_hover_text("Greyscale PNGs next to the result (_mask)")
                .on_disabled_hover_text("Masks are saved with PNG frames only; WebM keeps alpha");
        });
        ui.horizontal(|ui| {
            ui.weak("Device");
            egui::ComboBox::from_id_salt("ai_backend")
                .selected_text(ai.backend.label())
                .show_ui(ui, |ui| {
                    for &backend in Backend::ALL {
                        ui.selectable_value(&mut ai.backend, backend, backend.label());
                    }
                });
        });
        ui.separator();
        self.output_ui(ui);
        ui.add_space(5.0);
        let helper_ok = matches!(self.ai.probe, Some(Ok(_)));
        let ready = helper_ok
            && match self.settings.ai.source {
                SourceKind::Frame => self.player.file.is_some(),
                SourceKind::Range => has_range && self.tool_status.ffmpeg.is_ok(),
                SourceKind::Stitch => has_stitch,
            };
        let can_copy = ready && self.settings.ai.source != SourceKind::Range;
        let label = installed
            .iter()
            .find(|s| s.id == self.settings.ai.model)
            .map_or("Run", |s| match s.task {
                Task::Matte => "Remove Background",
            });
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                self.primary_action(ui, Action::AiRun, label, ready);
            });
        });
    }

    /// Queue the selected model on the selected source; `copy` puts the result on the
    /// clipboard instead of saving it.
    pub(super) fn run_ai(&mut self, copy: bool) {
        let options = self.settings.ai.clone();
        let Some(spec) = crate::models::catalog::get(&options.model) else {
            return self.error("Choose a model in the AI tab");
        };
        let root = self.models_root();
        if store::status(&root, spec) != Status::Installed {
            return self.error(format!("Install {} in the AI tab first", spec.name));
        }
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
                let base = expand_template(&self.settings.shot_template, &self.template_vars(&[]));
                let output = (!copy)
                    .then(|| self.available_output(&dir, &format!("{base}_{suffix}"), "png"));
                (Input::Frame(frame), video, output)
            }
            SourceKind::Range => {
                if copy {
                    return self
                        .error("Ranges are saved to a file or folder; they can't be copied");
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
                let output = (!copy)
                    .then(|| self.available_output(&dir, &format!("{base}_{suffix}"), "png"));
                (Input::Image(artifact), video, output)
            }
        };
        self.submit(ExportJob::Infer(Job {
            spec,
            model_dir: store::dir(&root, spec),
            source_video,
            input,
            fill: options.fill,
            mask: options.mask
                && (options.source != SourceKind::Range
                    || options.range_output == RangeOutput::Frames),
            backend: options.backend,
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
        let s = &self.settings;
        let fps = self.player.fps;
        let (frame_step, max_height) = match format {
            RangeOutput::Frames => (s.frames.step(fps), s.frames.height),
            RangeOutput::Gif => (
                ((fps / f64::from(s.anim_fps.max(1))).round() as u32).max(1),
                s.anim_height,
            ),
            RangeOutput::Webm | RangeOutput::Apng => (1, s.max_height),
        };
        let audio_ff_index = (s.include_audio && format == RangeOutput::Webm)
            .then(|| self.player.current(TrackKind::Audio)?.ff_index)
            .flatten();
        Ok(ClipJob {
            anime4k: Default::default(),
            input,
            start,
            end,
            format: ClipFormat::Frames,
            stream_copy: false,
            quality: s.quality,
            target_mb: None,
            audio_ff_index,
            subs: None,
            crop: if s.clip_crop { self.view_crop() } else { None },
            max_height,
            src_height: self.player.video_height,
            max_fps: None,
            src_fps: Some(fps),
            fps: s.anim_fps,
            anim: s.anim,
            encoder: s.encoder.clone(),
            use_gifsicle: false,
            loop_count: 1,
            frame_step,
            frame_prefix: None,
            output: PathBuf::new(),
        })
    }
}
