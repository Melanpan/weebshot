//! Search a whole video (or a marked range) for camera pans worth stitching.
//!
//! One streaming pass decodes small colour samples on the analysis grid,
//! measures motion between neighbours and settles pans as soon as later samples
//! can no longer change them, so only a short stretch of frames is held at once.
//! Each pan is listed with a rough panorama assembled from the analysis frames.
//! A thorough scan then runs the real stitch on every pan, in time order, and
//! replaces the rough panorama with the result.
use super::*;
use std::collections::VecDeque;
use std::path::Path;

/// A pan must reveal at least this much beyond one frame to be listed.
pub const MIN_TRAVEL: f32 = 0.15;
/// Longest stretch a single pan may hold in memory before it is settled as it is.
const MAX_PAN_SECONDS: f64 = 60.0;
/// Long edge of the rough panorama sent to the interface.
const PREVIEW_EDGE: u32 = 320;

#[derive(Clone, Debug)]
pub struct ScanJob {
    pub input: PathBuf,
    pub duration: f64,
    pub source_fps: f64,
    /// Search only this range; the whole video when `None`.
    pub range: Option<(f64, f64)>,
    pub options: Options,
    /// Stitch every pan found to confirm it, instead of listing candidates.
    pub thorough: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    /// Quick scan: found by motion analysis only.
    Unchecked,
    /// Thorough scan: waiting for its stitch.
    Pending,
    Passed {
        confidence: f32,
        dimensions: (u32, u32),
        frames: usize,
    },
    Failed(String),
}

#[derive(Clone)]
pub struct Scene {
    /// The range to stitch, on the source timeline.
    pub start: f64,
    pub end: f64,
    pub direction: &'static str,
    /// Image revealed beyond a single frame, in frame widths or heights.
    pub travel: f32,
    /// Rough panorama, or the real stitch's preview once checked.
    pub preview: RgbaImage,
    pub check: Check,
}

pub enum Event {
    Progress(f32, &'static str),
    Found(Scene),
    /// The scene at this index (in the order found) was stitched.
    Checked {
        index: usize,
        check: Check,
        preview: Option<RgbaImage>,
    },
}

/// Run a scan, reporting scenes as they are found. Returns how many were found.
pub fn scan(
    ffmpeg: &Path,
    id: u64,
    job: &ScanJob,
    cancel: &AtomicBool,
    mut emit: impl FnMut(Event),
) -> Result<usize> {
    let options = job.options.current();
    if !job.duration.is_finite() || job.duration <= 0.0 {
        bail!("Video duration is unavailable");
    }
    let (start, end) = job.range.unwrap_or((0.0, job.duration));
    if !(start.is_finite() && end.is_finite() && 0.0 <= start && start < end) {
        bail!("Choose a valid range to search");
    }
    emit(Event::Progress(0.0, "Reading video"));
    let (first, aspect) = decode::frame(ffmpeg, &job.input, start, cancel)?;
    let native = first.dimensions();
    drop(first);
    let scale = 320.0 / native.0.max(native.1) as f64;
    let size = (
        (native.0 as f64 * scale).round().max(24.0) as u32,
        (native.1 as f64 * scale).round().max(24.0) as u32,
    );
    let fps = options
        .sampling_fps
        .clamp(2.0, 16.0)
        .min(job.source_fps.max(2.0));
    let expected = ((end - start) * fps).max(1.0);
    let share = if job.thorough { 0.5 } else { 1.0 };
    let mut finder = Finder::new(&options, fps, size, aspect, start, job.source_fps);
    let mut scenes: Vec<Scene> = Vec::new();
    let found = |mut scene: Scene, scenes: &mut Vec<Scene>, emit: &mut dyn FnMut(Event)| {
        scene.end = scene.end.min(end);
        if job.thorough {
            scene.check = Check::Pending;
        }
        scenes.push(scene.clone());
        emit(Event::Found(scene));
    };
    decode::rgb_samples(ffmpeg, &job.input, start, end, fps, size, cancel, |frame| {
        for scene in finder.push(frame, cancel)? {
            found(scene, &mut scenes, &mut emit);
        }
        emit(Event::Progress(
            share * (finder.count as f64 / expected).min(1.0) as f32,
            "Looking for camera pans",
        ));
        Ok(())
    })?;
    for scene in finder.finish(cancel)? {
        found(scene, &mut scenes, &mut emit);
    }
    if !job.thorough {
        return Ok(scenes.len());
    }
    let total = scenes.len();
    let mut passed = 0;
    for (index, scene) in scenes.iter().enumerate() {
        check_cancel(cancel)?;
        emit(Event::Progress(
            0.5 + 0.5 * index as f32 / total.max(1) as f32,
            "Stitching each pan to check it",
        ));
        let stitch = Job {
            input: job.input.clone(),
            playhead: scene.start,
            duration: job.duration,
            range: Some((scene.start, scene.end.min(scene.start + 60.0))),
            source_fps: job.source_fps,
            options: Options {
                force: false,
                ..job.options.clone()
            },
        };
        let (check, preview) = match run(ffmpeg, id, &stitch, cancel, |_, _| {}) {
            Ok(out) if out.gain < SMALL_GAIN => (
                Check::Failed(format!(
                    "Adds only {:.0}% to a single frame",
                    out.gain.max(0.0) * 100.0
                )),
                None,
            ),
            Ok(out) => {
                passed += 1;
                let preview = fit(&out.preview, out.pixel_aspect);
                (
                    Check::Passed {
                        confidence: out.confidence,
                        dimensions: out.dimensions,
                        frames: out.frames,
                    },
                    Some(preview),
                )
            }
            Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
            Err(error) => (Check::Failed(format!("{error:#}")), None),
        };
        emit(Event::Checked {
            index,
            check,
            preview,
        });
    }
    crate::log::info(
        "stitch",
        format!("scene scan: {passed} of {total} pans stitched"),
    );
    Ok(total)
}

/// Scale a preview so its long edge is at most `PREVIEW_EDGE`, correcting
/// non-square pixels.
fn fit(image: &RgbaImage, pixel_aspect: f32) -> RgbaImage {
    let w = image.width() as f32 * pixel_aspect.clamp(0.25, 4.0);
    let h = image.height() as f32;
    let k = (PREVIEW_EDGE as f32 / w.max(h)).min(1.0);
    imageops::resize(
        image,
        ((w * k).round() as u32).max(1),
        ((h * k).round() as u32).max(1),
        FilterType::Triangle,
    )
}

/// Pans in `discovery[done..]` that later samples can no longer change, and the
/// index the next call must search from. With `end`, everything is settled.
/// `margin` pairs at the end are still open: a pan may continue into them, a
/// hold there may still end it, and the slow-pan baseline has not filled them.
/// A pan longer than `cap` pairs is settled even if it continues.
fn settled(
    discovery: &[Option<motion::Motion>],
    done: usize,
    end: bool,
    margin: usize,
    cap: usize,
    options: &Options,
    fps: f64,
) -> (Vec<(usize, usize)>, usize) {
    let slice = &discovery[done..];
    let open = |hi: usize| !end && hi + margin > slice.len();
    let mut out = Vec::new();
    let mut next = if end {
        slice.len()
    } else {
        slice.len().saturating_sub(margin)
    };
    let mut i = 0;
    while i < slice.len() {
        if !slice[i].is_some_and(|m| m.reliable(&options.thresholds) && m.moving()) {
            i += 1;
            continue;
        }
        let Ok((lo, hi)) = region(slice, i, options, fps) else {
            i += 1;
            continue;
        };
        if open(hi) && hi - lo < cap {
            next = next.min(lo);
            break;
        }
        out.push((done + lo, done + hi));
        i = hi.max(i + 1);
    }
    let next = next.max(out.last().map_or(0, |&(_, hi)| hi - done));
    (out, done + next)
}

/// Incremental pan discovery over a stream of analysis samples.
struct Finder<'a> {
    options: &'a Options,
    fps: f64,
    size: (u32, u32),
    aspect: (u32, u32),
    start: f64,
    source_fps: f64,
    /// Samples received so far.
    count: usize,
    /// Global sample index of `grays[0]` and `colors[0]`.
    base: usize,
    grays: VecDeque<GrayImage>,
    colors: VecDeque<RgbImage>,
    /// Motion from sample `i` to `i + 1`, for every sample so far.
    motions: Vec<Option<motion::Motion>>,
    /// `motions` with slow pans across holds filled in from a longer baseline.
    discovery: Vec<Option<motion::Motion>>,
    /// Samples before this are settled.
    done: usize,
    baseline: usize,
    margin: usize,
}

impl<'a> Finder<'a> {
    fn new(
        options: &'a Options,
        fps: f64,
        size: (u32, u32),
        aspect: (u32, u32),
        start: f64,
        source_fps: f64,
    ) -> Self {
        let baseline = (fps * 0.5).ceil().max(2.0) as usize;
        let pauses = if options.allow_pauses {
            (options.pause_seconds * fps).ceil() as usize
        } else {
            0
        };
        Self {
            options,
            fps,
            size,
            aspect,
            start,
            source_fps,
            count: 0,
            base: 0,
            grays: VecDeque::new(),
            colors: VecDeque::new(),
            motions: Vec::new(),
            discovery: Vec::new(),
            done: 0,
            baseline,
            margin: pauses + baseline + SUSTAINED + 2,
        }
    }

    /// Where the source frame behind sample `i` starts (or, with `end`, ends).
    /// FFmpeg's `fps` filter gives each sample the latest source frame that
    /// rounds to it: the last one before the midpoint to the next sample, not
    /// the one at the sample's nominal time, which may still be the previous shot.
    fn source_frame(&self, i: usize, end: bool) -> f64 {
        let src = self.source_fps;
        if !(src.is_finite() && src > 0.0) {
            return self.start + (i as f64 + if end { 0.5 } else { 0.0 }) / self.fps;
        }
        let midpoint = self.start + (i as f64 + 0.5) / self.fps;
        let frame = ((midpoint * src).ceil() - 1.0).max(0.0);
        // A hair past the frame's start, so rounding cannot land on the frame before.
        (frame + if end { 1.0 } else { 0.001 }) / src
    }

    fn gray(&self, i: usize) -> &GrayImage {
        &self.grays[i - self.base]
    }

    fn push(&mut self, frame: RgbImage, cancel: &AtomicBool) -> Result<Vec<Scene>> {
        let gray = motion::grayscale(&frame);
        let color = imageops::resize(
            &frame,
            (frame.width() / 2).max(1),
            (frame.height() / 2).max(1),
            FilterType::Triangle,
        );
        let n = self.count;
        self.grays.push_back(gray);
        self.colors.push_back(color);
        self.count += 1;
        if n == 0 {
            return Ok(Vec::new());
        }
        let thresholds = &self.options.thresholds;
        let m = motion::estimate(self.gray(n - 1), self.gray(n), thresholds);
        self.motions.push(m);
        self.discovery.push(m);
        // Same slow-pan baseline as a stitch's discovery: a run of holds that
        // together move is a slow pan, not a pause.
        if n >= self.baseline {
            let i = n - self.baseline;
            if self.motions[i..n]
                .iter()
                .all(|m| m.is_some_and(|m| m.reliable(thresholds) && !m.moving()))
            {
                let m = motion::refine(self.gray(i), self.gray(n), (0, 0), 4, thresholds);
                if m.reliable(thresholds) && m.moving() {
                    self.discovery[i] = Some(m);
                }
            }
        }
        if n.is_multiple_of(32) {
            return self.settle(false, cancel);
        }
        Ok(Vec::new())
    }

    fn finish(&mut self, cancel: &AtomicBool) -> Result<Vec<Scene>> {
        if self.count < 2 {
            return Ok(Vec::new());
        }
        self.settle(true, cancel)
    }

    fn settle(&mut self, end: bool, cancel: &AtomicBool) -> Result<Vec<Scene>> {
        let cap = (MAX_PAN_SECONDS * self.fps) as usize;
        let (regions, done) = settled(
            &self.discovery,
            self.done,
            end,
            self.margin,
            cap,
            self.options,
            self.fps,
        );
        let mut scenes = Vec::new();
        for (lo, hi) in regions {
            check_cancel(cancel)?;
            if let Some(scene) = self.scene(lo, hi, cancel)? {
                scenes.push(scene);
            }
        }
        self.done = done;
        // Keep what the next settle and the slow-pan baseline still need.
        let keep = self.done.min(self.count.saturating_sub(self.baseline + 1));
        while self.base < keep {
            self.grays.pop_front();
            self.colors.pop_front();
            self.base += 1;
        }
        Ok(scenes)
    }

    /// The pan from sample `lo` to `hi`, if it is worth listing.
    fn scene(&mut self, lo: usize, hi: usize, cancel: &AtomicBool) -> Result<Option<Scene>> {
        let size = self.size;
        let (dx, dy) = self.discovery[lo..hi]
            .iter()
            .flatten()
            .fold((0, 0), |(x, y), m| (x + m.dx, y + m.dy));
        let travel = (dx.abs() as f32 / size.0 as f32).max(dy.abs() as f32 / size.1 as f32);
        if travel < MIN_TRAVEL {
            return Ok(None);
        }
        let grays = self.grays.make_contiguous();
        let Ok(positions) = positions(
            grays,
            &self.motions[self.base..],
            lo - self.base,
            hi - self.base,
            cancel,
            self.options,
        ) else {
            return Ok(None);
        };
        let selected = select(&positions, size, self.options);
        if selected.len() < 2 {
            return Ok(None);
        }
        let Ok((min, (w, h))) = bounds(&positions, size) else {
            return Ok(None);
        };
        // Rounded adjacent steps undercount a slow pan; trust whichever is larger.
        let travel = travel
            .max(((w - size.0) as f32 / size.0 as f32).max((h - size.1) as f32 / size.1 as f32));
        let first = positions[0];
        let last = positions[positions.len() - 1];
        let (dx, dy) = last.delta(first);
        let direction = if dx.abs() > dy.abs() * 3 {
            if dx > 0 { "Right" } else { "Left" }
        } else if dy.abs() > dx.abs() * 3 {
            if dy > 0 { "Down" } else { "Up" }
        } else {
            "Diagonal"
        };
        // Assemble the selected colour samples at half analysis size.
        let colors = self.colors.make_contiguous();
        let mut canvas = RgbaImage::new((w / 2).max(1), (h / 2).max(1));
        for &k in &selected {
            let p = positions[k];
            let frame = image::DynamicImage::ImageRgb8(colors[lo - self.base + k].clone());
            imageops::overlay(
                &mut canvas,
                &frame.to_rgba8(),
                ((p.x - min.x) / 2) as i64,
                ((p.y - min.y) / 2) as i64,
            );
        }
        let aspect = self.aspect.0 as f32 / self.aspect.1.max(1) as f32;
        Ok(Some(Scene {
            start: self.source_frame(lo, false),
            end: self.source_frame(hi, true),
            direction,
            travel,
            preview: fit(&canvas, aspect),
            check: Check::Unchecked,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use motion::Motion;

    fn moving(dx: i32, dy: i32) -> Option<Motion> {
        Some(Motion {
            dx,
            dy,
            error: 1.0,
            support: 1.0,
        })
    }

    /// Pans, holds, cuts and a reversal, as the motions between samples.
    fn episode() -> Vec<Option<Motion>> {
        let mut m = Vec::new();
        for _ in 0..3 {
            m.extend(std::iter::repeat_n(moving(0, 0), 40));
            m.extend(std::iter::repeat_n(moving(0, -6), 30));
            m.push(None);
            m.extend(std::iter::repeat_n(moving(0, 0), 9));
            m.extend(std::iter::repeat_n(moving(8, 0), 25));
            m.extend(std::iter::repeat_n(moving(-8, 0), 25));
            m.push(None);
            m.extend(std::iter::repeat_n(moving(3, 2), 70));
            m.extend(std::iter::repeat_n(moving(0, 0), 3));
            m.extend(std::iter::repeat_n(moving(3, 2), 20));
        }
        m
    }

    #[test]
    fn streaming_settles_the_same_pans_as_one_pass() {
        let options = Options::default();
        let fps = 8.0;
        let motions = episode();
        let (whole, _) = settled(&motions, 0, true, 0, usize::MAX, &options, fps);
        assert!(whole.len() >= 9, "{whole:?}");
        for step in [1, 7, 32, 100] {
            let mut done = 0;
            let mut found = Vec::new();
            let mut len = 0;
            while len < motions.len() {
                len = (len + step).min(motions.len());
                let (regions, next) =
                    settled(&motions[..len], done, false, 12, usize::MAX, &options, fps);
                assert!(next >= done && next <= len);
                found.extend(regions);
                done = next;
            }
            let (rest, _) = settled(&motions, done, true, 12, usize::MAX, &options, fps);
            found.extend(rest);
            assert_eq!(found, whole, "step {step}");
        }
    }

    #[test]
    fn an_endless_pan_is_settled_at_the_cap() {
        let options = Options::default();
        let motions = vec![moving(4, 0); 400];
        let (regions, next) = settled(&motions, 0, false, 12, 100, &options, 8.0);
        assert_eq!(regions.len(), 1);
        assert!(regions[0].1 - regions[0].0 >= 100 && next >= regions[0].1);
    }
}
