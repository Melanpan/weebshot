//! Finding the stitchable pan in a window: extending motion samples into regions,
//! picking the frames to include, and bounding the result.
use super::{MAX_EDGE, MAX_PIXELS, Options, Position, SUSTAINED, check_cancel, motion};
use anyhow::{Context, Result, bail};
use image::GrayImage;
use std::sync::atomic::AtomicBool;

/// A pan ends where its speed changes this many times over between samples,
/// plus `SPEED_SLACK` analysis pixels so slow pans may ease in and out.
const SPEED_JUMP: f32 = 2.5;
const SPEED_SLACK: f32 = 4.0;
/// Pairs slower than this (analysis pixels) carry too little direction to
/// widen a pan's turn or to become the direction the next pair is compared
/// with; they only have to continue it.
const MIN_TURN_SPEED: f32 = 2.0;

/// Extend from a seed, stopping before scene cuts, reversals, or long holds.
/// Motion on either side is interpreted in increasing timestamp order.
fn speed(m: motion::Motion) -> f32 {
    (m.dx as f32).hypot(m.dy as f32)
}

/// Whether two pairs move at a similar pace; see `SPEED_JUMP`.
fn speed_matches(a: motion::Motion, b: motion::Motion) -> bool {
    let (a, b) = (speed(a), speed(b));
    a.max(b) <= SPEED_JUMP * a.min(b) + SPEED_SLACK
}

/// Change in contrast, in log-percent, across the overlap of two consecutive
/// samples aligned by `m` (`b(x, y)` shows `a(x + dx, y + dy)`). The overlap
/// holds the same artwork, so a pan stays near zero, also under a light or
/// vignette fixed to the screen; a dissolve, flash or fade blends the frame
/// toward another picture or a flat colour and shifts it steadily.
pub(crate) fn overlap_contrast(a: &GrayImage, b: &GrayImage, m: motion::Motion) -> Option<f32> {
    let (w, h) = (a.width() as i32, a.height() as i32);
    let (x0, y0) = (0.max(-m.dx), 0.max(-m.dy));
    let (x1, y1) = (w.min(w - m.dx), h.min(h - m.dy));
    if x1 - x0 < 8 || y1 - y0 < 8 || b.dimensions() != a.dimensions() {
        return None;
    }
    let (mut sa, mut sb, mut qa, mut qb, mut n) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for y in (y0..y1).step_by(4) {
        for x in (x0..x1).step_by(4) {
            let va = a.get_pixel((x + m.dx) as u32, (y + m.dy) as u32)[0] as f64;
            let vb = b.get_pixel(x as u32, y as u32)[0] as f64;
            sa += va;
            sb += vb;
            qa += va * va;
            qb += vb * vb;
            n += 1.0;
        }
    }
    let var = |s: f64, q: f64| (q / n - (s / n).powi(2)).max(0.0);
    let (va, vb) = (var(sa, qa), var(sb, qb));
    (va > 1.0).then(|| ((vb / va).sqrt().ln() * 100.0) as f32)
}

/// Contrast change per pair that counts toward a fade (log-percent).
const FADE_STEP: f32 = 0.8;
/// Total contrast loss that makes a run of such pairs a fade. Measured on the
/// curated set: a flash dissolving into the next shot lost about 21, a dissolve
/// to white about 29; light easing across a tilt about 14.
const FADE_TOTAL: f32 = 16.0;
/// Pairs a fade lasts at least: a flickering sign jumps for one or two.
const FADE_PAIRS: usize = 4;
/// Calm pairs that must come before a fade: a pan that drifts from its first
/// pair is lit that way, not fading.
const FADE_CALM: usize = 3;
const FADE_CALM_STEP: f32 = 0.6;
/// Pairs that may follow a fade before the pan ends: a dissolve ends the shot,
/// while credits fading over a long ED pan come and go.
const FADE_TAIL: usize = 8;

/// First pair of the fade that ends a pan, from its per-pair contrast changes:
/// a run of at least `FADE_PAIRS` losses of `FADE_STEP` or more that adds up to
/// `FADE_TOTAL`, after `FADE_CALM` calm pairs and within `FADE_TAIL` pairs of
/// the end. Leaving a shot, a dissolve, a flash or a fade to a colour all blend
/// the frame toward something flatter or unrelated, so contrast falls; rising
/// contrast is the lighting changing.
pub(crate) fn fade_start(changes: &[Option<f32>]) -> Option<usize> {
    let loss = |c: Option<f32>| c.is_some_and(|c| c <= -FADE_STEP);
    let mut i = FADE_CALM;
    while i < changes.len() {
        if !loss(changes[i]) {
            i += 1;
            continue;
        }
        let end = (i..changes.len())
            .find(|&j| !loss(changes[j]))
            .unwrap_or(changes.len());
        let total: f32 = changes[i..end].iter().flatten().sum();
        let calm = changes[i - FADE_CALM..i]
            .iter()
            .all(|c| c.is_some_and(|c| c.abs() < FADE_CALM_STEP));
        if calm && end - i >= FADE_PAIRS && -total >= FADE_TOTAL && changes.len() - end <= FADE_TAIL
        {
            return Some(i);
        }
        i = end;
    }
    None
}

pub(crate) fn region(
    motions: &[Option<motion::Motion>],
    seed: usize,
    options: &Options,
    fps: f64,
) -> Result<(usize, usize)> {
    let pause_limit = if options.allow_pauses {
        (options.pause_seconds * fps).ceil() as usize
    } else {
        0
    };
    let radius = (fps * options.pause_seconds.max(0.5)).ceil() as usize;
    let mut nearby: Vec<_> =
        (seed.saturating_sub(radius)..(seed + radius + 1).min(motions.len())).collect();
    nearby.sort_by_key(|&i| i.abs_diff(seed));
    // Walk outward from the nearest moving pair, not from the playhead itself:
    // a playhead on a hold or an unmatched pair (the first frame of a clip,
    // the frame after a cut) would otherwise end the walk before it starts.
    // Skip a pair whose moving neighbours all go at another speed, so a lone
    // fast pair at the start of a clip does not set the pace for the pan
    // after it. A pair without moving neighbours may still anchor a pan.
    let candidates: Vec<_> = nearby
        .into_iter()
        .filter_map(|i| Some((i, motions[i]?)))
        .filter(|(_, m)| m.reliable(&options.thresholds) && m.moving())
        .collect();
    let lone = |&(i, m): &(usize, motion::Motion)| {
        let neighbours: Vec<_> = [i.checked_sub(1), Some(i + 1)]
            .into_iter()
            .flatten()
            .filter_map(|j| motions.get(j).copied().flatten())
            .filter(|n| n.reliable(&options.thresholds) && n.moving())
            .collect();
        !neighbours.is_empty() && neighbours.iter().all(|&n| !speed_matches(n, m))
    };
    let (anchor, reference) = candidates
        .iter()
        .find(|c| !lone(c))
        .or(candidates.first())
        .copied()
        .context("No coherent camera pan near the playhead. Try marking In and Out, then Stitch Selection.")?;
    // A camera move may curve: each pair is compared with the moving pair
    // next to it, not with the anchor. It ends where the speed changes and
    // stays changed for `SUSTAINED` more pairs (a whip pan easing into a slow
    // one turns gradually but slows several times over; a fast pan's own ease
    // in and out does not last), and before its directions span a right
    // angle, which the solver would refuse as a reversal. A lone pair at
    // another speed, such as the first pair of a pan the clip starts inside,
    // is kept without becoming the reference for the next one.
    let follows = |m: motion::Motion, previous: motion::Motion| {
        let dot = m.dx * previous.dx + m.dy * previous.dy;
        let cross = (m.dx * previous.dy - m.dy * previous.dx).abs();
        dot > 0 && cross as f32 <= dot as f32 * options.direction_tolerance + 1.0
    };
    let same_speed = speed_matches;
    let reliable = |i: usize| {
        motions
            .get(i)
            .copied()
            .flatten()
            .filter(|m| m.reliable(&options.thresholds))
    };
    let turn = std::cell::Cell::new((0.0f32, 0.0f32));
    let turns = |m: motion::Motion| {
        if speed(m) < MIN_TURN_SPEED {
            return true;
        }
        let dot = (m.dx * reference.dx + m.dy * reference.dy) as f32;
        let cross = (m.dx * reference.dy - m.dy * reference.dx) as f32;
        let angle = cross.atan2(dot);
        let (lo, hi) = turn.get();
        let (lo, hi) = (lo.min(angle), hi.max(angle));
        if hi - lo >= std::f32::consts::FRAC_PI_2 {
            return false;
        }
        turn.set((lo, hi));
        true
    };
    let walk = |back: bool| {
        let mut previous = reference;
        let mut absorbed = false;
        let mut frame = anchor;
        let mut last = anchor;
        let mut pauses = 0;
        loop {
            let pair = if back {
                if frame == 0 {
                    break;
                }
                frame - 1
            } else {
                if frame >= motions.len() {
                    break;
                }
                frame
            };
            let Some(m) = reliable(pair) else {
                break;
            };
            frame = if back { frame - 1 } else { frame + 1 };
            if !m.moving() {
                pauses += 1;
                if pauses > pause_limit {
                    break;
                }
                last = frame;
                continue;
            }
            if !follows(m, previous) {
                break;
            }
            let lone = !same_speed(m, previous);
            if lone {
                let mut pace = m;
                let sustained = (1..=SUSTAINED).all(|k| {
                    let beyond = if back {
                        pair.checked_sub(k)
                    } else {
                        Some(pair + k)
                    };
                    beyond.and_then(reliable).is_some_and(|n| {
                        let held = n.moving() && follows(n, pace) && same_speed(n, pace);
                        pace = n;
                        held
                    })
                });
                if absorbed || sustained {
                    break;
                }
            }
            if !turns(m) {
                break;
            }
            // A pair of a pixel or two says little about direction; it must
            // follow the reference without replacing it.
            if !lone && speed(m) >= MIN_TURN_SPEED {
                previous = m;
            }
            absorbed = lone;
            pauses = 0;
            last = frame;
        }
        last
    };
    Ok((walk(true), walk(false)))
}

/// Every coherent pan in the window that travels far enough to stitch: nearest
/// the seed first, or by decreasing travel without one.
pub(crate) fn other_regions(
    motions: &[Option<motion::Motion>],
    seed: Option<usize>,
    options: &Options,
    fps: f64,
    size: (u32, u32),
) -> Vec<(usize, usize)> {
    let mut regions: Vec<((usize, usize), f32)> = Vec::new();
    for (i, m) in motions.iter().enumerate() {
        if regions.last().is_some_and(|&((_, hi), _)| i < hi)
            || !m.is_some_and(|m| m.reliable(&options.thresholds) && m.moving())
        {
            continue;
        }
        let Ok((lo, hi)) = region(motions, i, options, fps) else {
            continue;
        };
        let (dx, dy) = motions[lo..hi]
            .iter()
            .flatten()
            .fold((0, 0), |(x, y), m| (x + m.dx, y + m.dy));
        let travel = (dx.abs() as f32 / size.0 as f32).max(dy.abs() as f32 / size.1 as f32);
        if travel >= options.min_travel {
            regions.push(((lo, hi), travel));
        }
    }
    match seed {
        Some(seed) => regions.sort_by_key(|&((lo, hi), _)| {
            if seed < lo {
                lo - seed
            } else {
                seed.saturating_sub(hi)
            }
        }),
        None => regions.sort_by(|a, b| b.1.total_cmp(&a.1)),
    }
    regions.into_iter().map(|(span, _)| span).collect()
}

pub(crate) fn positions(
    frames: &[GrayImage],
    motions: &[Option<motion::Motion>],
    lo: usize,
    hi: usize,
    cancel: &AtomicBool,
    options: &Options,
) -> Result<Vec<Position>> {
    let mut positions = vec![Position::default()];
    for i in lo + 1..=hi {
        check_cancel(cancel)?;
        let m=motions[i-1].filter(|m|m.reliable(&options.thresholds)).context("Scene cut, insufficient overlap, or excessive animation in selection. Narrow the In/Out range.")?;
        let mut pos = positions[i - lo - 1].plus(m);
        // Recheck a nonadjacent overlapping frame. Match the oldest nearby reference
        // directly instead of integrating all intervening rounded displacements.
        for j in (lo..i.saturating_sub(1))
            .rev()
            .take(24)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let delta = pos.delta(positions[j - lo]);
            if delta.0.abs() < (frames[i].width() / 4) as i32
                && delta.1.abs() < (frames[i].height() / 4) as i32
            {
                let direct = motion::refine(&frames[j], &frames[i], delta, 3, &options.thresholds);
                if direct.reliable(&options.thresholds) {
                    pos = positions[j - lo].plus(direct);
                    break;
                }
            }
        }
        positions.push(pos);
    }
    Ok(positions)
}

pub(crate) fn select(positions: &[Position], size: (u32, u32), options: &Options) -> Vec<usize> {
    let mut selected = vec![0];
    for i in 1..positions.len() {
        let last = *selected.last().unwrap();
        let (dx, dy) = positions[i].delta(positions[last]);
        let travel = (dx.abs() as f32 / size.0 as f32).max(dy.abs() as f32 / size.1 as f32);
        if travel >= options.selection_travel.clamp(0.02, 0.25) {
            selected.push(i);
        }
    }
    let last = positions.len() - 1;
    if positions[last] != positions[*selected.last().unwrap()] {
        selected.push(last);
    }
    selected
}

/// A marked range is authoritative about where to look, not a promise that
/// every pair matches. Keep the run of reliable pairs that reveals the most.
pub(crate) fn best_segment(
    motions: &[Option<motion::Motion>],
    size: (u32, u32),
    thresholds: &motion::Thresholds,
) -> Option<(usize, usize)> {
    let mut best: Option<((usize, usize), f32)> = None;
    let mut start = 0;
    for end in 0..=motions.len() {
        let reliable = motions
            .get(end)
            .is_some_and(|m| m.is_some_and(|m| m.reliable(thresholds)));
        if reliable {
            continue;
        }
        // A lone matching pair is more often two shots that happen to agree
        // on flat fills than a pan; require at least two consecutive pairs.
        if end >= start + 2 {
            let (dx, dy) = motions[start..end]
                .iter()
                .flatten()
                .fold((0, 0), |(x, y), m| (x + m.dx, y + m.dy));
            let travel = (dx.abs() as f32 / size.0 as f32).max(dy.abs() as f32 / size.1 as f32);
            if best.is_none_or(|(_, t)| travel > t) {
                best = Some(((start, end), travel));
            }
        }
        start = end + 1;
    }
    best.map(|(span, _)| span)
}

/// Pick one connected, consistently aligned sequence. Rank by revealed area,
/// rather than frame count, so a long stationary tail cannot beat a real pan.
pub(crate) fn best_component(
    positions: &[Position],
    groups: &[usize],
    size: (u32, u32),
    min_travel: f32,
) -> Option<usize> {
    (0..=*groups.last()?)
        .filter_map(|group| {
            let points: Vec<_> = positions
                .iter()
                .zip(groups)
                .filter(|(_, g)| **g == group)
                .map(|(p, _)| *p)
                .collect();
            if points.len() < 2 {
                return None;
            }
            let minx = points.iter().map(|p| p.x).min()?;
            let maxx = points.iter().map(|p| p.x).max()?;
            let miny = points.iter().map(|p| p.y).min()?;
            let maxy = points.iter().map(|p| p.y).max()?;
            let dx = (maxx - minx) as f32 / size.0 as f32;
            let dy = (maxy - miny) as f32 / size.1 as f32;
            if dx.max(dy) < min_travel {
                return None;
            }
            Some((group, dx + dy))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(group, _)| group)
}

pub(crate) fn bounds(positions: &[Position], size: (u32, u32)) -> Result<(Position, (u32, u32))> {
    let min = Position {
        x: positions.iter().map(|p| p.x).min().unwrap_or(0),
        y: positions.iter().map(|p| p.y).min().unwrap_or(0),
    };
    let max = Position {
        x: positions.iter().map(|p| p.x).max().unwrap_or(0),
        y: positions.iter().map(|p| p.y).max().unwrap_or(0),
    };
    let w = (max.x as i64 - min.x as i64 + size.0 as i64) as u64;
    let h = (max.y as i64 - min.y as i64 + size.1 as i64) as u64;
    if w > MAX_EDGE as u64 || h > MAX_EDGE as u64 || w * h > MAX_PIXELS {
        bail!("Stitch exceeds the 32 megapixel / 16384 pixel edge limit. Select a shorter range.");
    }
    Ok((min, (w as u32, h as u32)))
}
