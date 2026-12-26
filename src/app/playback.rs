//! Shuttle playback and one-shot range previews: speed control, reverse seeking by
//! playhead, and playing marked In/Out ranges.

use std::time::{Duration, Instant};

use eframe::egui;

use super::{App, widgets};

impl App {
    /// Start/stop/change shuttle playback. Forwards uses mpv's speed; backwards is done by
    /// seeking (mpv's reverse playback is very slow), see `tick_playback`.
    pub(super) fn set_shuttle(&mut self, speed: f64) {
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
    pub(super) fn nudge_shuttle(&mut self, steps: i32) {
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

    pub(super) fn stop_shuttle(&mut self) {
        if self.shuttle != 0.0 {
            self.set_shuttle(0.0);
        }
    }

    /// Play from `a` to `b` once, then pause.
    pub(super) fn play_range(&mut self, a: f64, b: f64) {
        self.stop_shuttle();
        self.player.seek(a, true);
        self.player.set_pause(false);
        self.play_until = Some((b, Instant::now()));
    }

    /// Preview the whole marked clip: play from In through to Out (or the end, if no
    /// Out is set), then pause.
    pub(super) fn play_from_in(&mut self) {
        let Some(a) = self.in_point else {
            return self.error("Set an In point first");
        };
        let b = self.out_point.unwrap_or(self.player.duration);
        self.play_range(a, b);
    }

    /// Preview where the Out point lands: play from the playhead to Out, then pause,
    /// without jumping back to In first.
    pub(super) fn play_to_out(&mut self) {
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
    pub(super) fn tick_playback(&mut self, ctx: &egui::Context) {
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
}
