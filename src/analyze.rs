//! Turns one beatmap + replay into circle-aim metrics.
//!
//! Stable replays do not store per-object judgements, so hits are
//! reconstructed: each key press is matched against the earliest unjudged
//! object (osu!stable note lock) using the hit windows and circle radius.
//!
//! A slider's head (its first click) is an aim object like a circle: the
//! click is judged on position and timing. The rest of the slider is not
//! followed, but its end position is where the next jump is measured from.
//!
//! Known approximations: stacking offsets are ignored, and lazer-only mods
//! that change difficulty are not visible in the legacy mod bitmask.

use crate::beatmap::{self, Beatmap, Kind};
use crate::replay::{Frame, Replay};
use crate::util;

pub const MOD_EZ: u32 = 1 << 1;
pub const MOD_HR: u32 = 1 << 4;
pub const MOD_DT: u32 = 1 << 6;
pub const MOD_RELAX: u32 = 1 << 7;
pub const MOD_HT: u32 = 1 << 8;
pub const MOD_NC: u32 = 1 << 9;
pub const MOD_AUTO: u32 = 1 << 11;
pub const MOD_AUTOPILOT: u32 = 1 << 13;
pub const MOD_CINEMA: u32 = 1 << 22;
/// Plays with these mods are not the player's own aim and are skipped.
pub const MODS_NOT_PLAYED: u32 = MOD_RELAX | MOD_AUTO | MOD_AUTOPILOT | MOD_CINEMA;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayMetrics {
    pub n_objects: usize,
    /// Circle-aim objects: circles and slider heads at least `jump_thresh`
    /// radii away from where the previous circle or slider ended.
    pub n_aim: usize,
    pub n300_aim: usize,
    pub n_miss_aim: usize,
    /// n300_aim / n_aim.
    pub acc300: f64,
    /// Mean cursor-to-centre distance in radii (at the press for hits, at
    /// the object's time for misses).
    pub norm_err: f64,
    pub cs: f64,
    pub od: f64,
    pub ar: f64,
    /// BPM after DT/HT.
    pub bpm: f64,
    pub radius: f64,
    /// Mean and 90th percentile jump distance of circle-aim objects, in radii.
    pub jump_mean: f64,
    pub jump_p90: f64,
    /// Mean cursor speed needed for circle-aim jumps, in px per real ms.
    pub vel_mean: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Judge {
    None,
    Miss,
    /// Hit with this timing error (ms) and cursor distance (px).
    Hit(f64, f64),
}

fn cursor_at(frames: &[Frame], t: f64) -> (f64, f64) {
    let i = frames.partition_point(|f| (f.time as f64) <= t);
    if i == 0 {
        return (frames[0].x as f64, frames[0].y as f64);
    }
    let a = &frames[i - 1];
    let Some(b) = frames.get(i) else {
        return (a.x as f64, a.y as f64);
    };
    let span = (b.time - a.time) as f64;
    let k = if span > 0.0 { (t - a.time as f64) / span } else { 0.0 };
    (
        a.x as f64 + (b.x - a.x) as f64 * k,
        a.y as f64 + (b.y - a.y) as f64 * k,
    )
}

pub fn analyze(bm: &Beatmap, rp: &Replay, jump_thresh: f64) -> Option<PlayMetrics> {
    let mods = rp.mods;
    let (mut cs, mut od, mut ar) = (bm.cs, bm.od, bm.ar);
    if mods & MOD_HR != 0 {
        cs = (cs * 1.3).min(10.0);
        od = (od * 1.4).min(10.0);
        ar = (ar * 1.4).min(10.0);
    }
    if mods & MOD_EZ != 0 {
        cs /= 2.0;
        od /= 2.0;
        ar /= 2.0;
    }
    let speed = if mods & (MOD_DT | MOD_NC) != 0 {
        1.5
    } else if mods & MOD_HT != 0 {
        0.75
    } else {
        1.0
    };
    let radius = beatmap::radius(cs);
    // Stable truncates the windows and compares with "<" on integer times.
    let w300 = (80.0 - 6.0 * od).floor() - 0.5;
    let w50 = (200.0 - 10.0 * od).floor() - 0.5;
    let flip = mods & MOD_HR != 0;

    let mut frames: Vec<Frame> = rp.frames.clone();
    frames.sort_by_key(|f| f.time);
    let last_time = frames.last()?.time as f64;

    // Objects the replay actually reached (a failed play stops early).
    let fy = |y: f64| if flip { 384.0 - y } else { y };
    let reached = || bm.objects.iter().filter(|o| o.time <= last_time);
    let objs: Vec<(f64, f64, f64, Kind)> = reached().map(|o| (o.x, fy(o.y), o.time, o.kind)).collect();
    // Where and when each object leaves the cursor: the slider's far end, or
    // the object itself for a circle.
    let ends: Vec<(f64, f64, f64)> = reached().map(|o| (o.end_x, fy(o.end_y), o.end_time)).collect();
    if objs.is_empty() {
        return None;
    }

    // Key presses: a left or right button going from up to down.
    let mut presses: Vec<(f64, f64, f64)> = Vec::new();
    let (mut pl, mut pr) = (false, false);
    for f in &frames {
        let l = f.keys & 5 != 0;
        let r = f.keys & 10 != 0;
        if (l && !pl) || (r && !pr) {
            presses.push((f.time as f64, f.x as f64, f.y as f64));
        }
        pl = l;
        pr = r;
    }

    let mut judged = vec![Judge::None; objs.len()];
    let mut pi = 0;
    for (i, &(x, y, t, kind)) in objs.iter().enumerate() {
        if kind == Kind::Spinner {
            continue;
        }
        judged[i] = Judge::Miss;
        while let Some(&(pt, px, py)) = presses.get(pi) {
            if pt > t + w50 {
                break; // this press belongs to a later object
            }
            pi += 1;
            if pt < t - w50 {
                continue; // too early for anything: wasted click
            }
            let d = ((px - x).powi(2) + (py - y).powi(2)).sqrt();
            if d <= radius {
                judged[i] = Judge::Hit((pt - t).abs(), d);
                break;
            }
        }
    }

    let mut m = PlayMetrics {
        n_objects: objs.len(),
        cs,
        od,
        ar,
        bpm: bm.bpm * speed,
        radius,
        ..Default::default()
    };
    let mut jumps = Vec::new();
    let mut vels = Vec::new();
    let mut errs = Vec::new();
    for i in 1..objs.len() {
        let (px, py, pt) = ends[i - 1];
        let (x, y, t, k) = objs[i];
        // Circles and slider heads count. After a spinner the cursor can be
        // anywhere, so there is no jump to measure.
        if k == Kind::Spinner || objs[i - 1].3 == Kind::Spinner {
            continue;
        }
        let dist = ((x - px).powi(2) + (y - py).powi(2)).sqrt();
        if dist < jump_thresh * radius {
            continue;
        }
        m.n_aim += 1;
        jumps.push(dist / radius);
        if t > pt {
            vels.push(dist / ((t - pt) / speed));
        }
        match judged[i] {
            Judge::Hit(dt, d) => {
                if dt <= w300 {
                    m.n300_aim += 1;
                }
                errs.push(d / radius);
            }
            _ => {
                m.n_miss_aim += 1;
                let (cx, cy) = cursor_at(&frames, t);
                errs.push(((cx - x).powi(2) + (cy - y).powi(2)).sqrt() / radius);
            }
        }
    }
    if m.n_aim > 0 {
        m.acc300 = m.n300_aim as f64 / m.n_aim as f64;
        m.norm_err = util::mean(&errs);
        m.jump_mean = util::mean(&jumps);
        jumps.sort_by(|a, b| a.total_cmp(b));
        m.jump_p90 = util::percentile(&jumps, 0.9);
        m.vel_mean = util::mean(&vels);
    }
    Some(m)
}
