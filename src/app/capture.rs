//! Screenshots and frame capture: plain player stills, ffmpeg-rendered crops and
//! Anime4K upscaled frames, all queued as background jobs.

use std::path::{Path, PathBuf};

use crate::export::ffmpeg::StillJob;
use crate::export::{self, Crop, ExportJob, SubMode};
use crate::log;
use crate::sounds::Sound;

use super::App;

impl App {
    pub(super) fn take_screenshot(&mut self, subs: SubMode) {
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

    pub(super) fn queue_upscaled_frame(
        &mut self,
        burn: bool,
        output: Option<PathBuf>,
    ) -> Result<(), String> {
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
    pub(super) fn capture_frame(
        &mut self,
        burn: bool,
    ) -> Result<(PathBuf, export::anime4k::Frame), String> {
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

    pub(super) fn poll_screenshots(&mut self) {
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
}
