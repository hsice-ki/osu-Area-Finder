//! Simulated tablet areas: re-judge past replays as if they were played on a
//! different area, and suggest the area with the best predicted 300 rate.
//!
//! Replays store screen cursor positions. A different area changes how far the
//! cursor moves for the same hand movement, by `played / candidate` per axis.
//! Two models turn that into new cursor paths:
//!
//! - **Rescale:** the whole path is scaled about the playfield centre. This
//!   assumes the hand moves exactly as before, so it favours the area the
//!   play was made on.
//! - **Jitter:** the smooth path (a moving average) is kept, as if you adapted
//!   your arm movement to the new area, and only the fast residual (jitter and
//!   last-moment corrections) is scaled. A smaller area makes jitter larger.
//!
//! Known limit: the residual is anything faster than `smooth_ms`, so it also
//! contains real quick aim corrections. Both models ignore the screen edge.

use crate::analyze;
use crate::beatmap::Beatmap;
use crate::config::SimSettings;
use crate::replay::{Frame, Replay};
use crate::store::{area_key, Play};
use crate::util::{self, Rng};
use std::collections::HashMap;

/// Centre of the 512x384 osu! playfield.
const CENTRE: (f64, f64) = (256.0, 192.0);
const MAX_GRID: usize = 200;
const BOOT_REPS: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Jitter,
    Rescale,
}

impl Model {
    pub const ALL: [Model; 2] = [Model::Jitter, Model::Rescale];

    pub fn label(self) -> &'static str {
        match self {
            Model::Jitter => "Smooth path + jitter",
            Model::Rescale => "Cursor rescale",
        }
    }
}

/// What a model suggests, ready to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Suggestion {
    pub label: &'static str,
    /// `WIDTHxHEIGHT` in mm, set only when the safety bar was passed.
    pub recommended: Option<String>,
    /// One line: the best candidate, or why there is none.
    pub detail: String,
}

/// Simulated 300 counts, per play and area, kept between runs.
#[derive(Default)]
pub struct Cache {
    sig: String,
    n300: HashMap<(String, i64, i64), usize>,
}

fn key(w: f64, h: f64) -> (i64, i64) {
    ((w * 1000.0).round() as i64, (h * 1000.0).round() as i64)
}

/// New cursor path for scale factors `kx`, `ky` (played area / candidate area).
/// `frames` must be sorted by time.
pub fn transform(frames: &[Frame], model: Model, kx: f64, ky: f64, smooth_ms: f64) -> Vec<Frame> {
    match model {
        Model::Rescale => frames
            .iter()
            .map(|f| Frame {
                x: (CENTRE.0 + (f.x as f64 - CENTRE.0) * kx) as f32,
                y: (CENTRE.1 + (f.y as f64 - CENTRE.1) * ky) as f32,
                ..f.clone()
            })
            .collect(),
        Model::Jitter => {
            let (mut sx, mut sy) = (vec![0.0], vec![0.0]);
            for f in frames {
                sx.push(sx.last().unwrap() + f.x as f64);
                sy.push(sy.last().unwrap() + f.y as f64);
            }
            let half = smooth_ms / 2.0;
            frames
                .iter()
                .map(|f| {
                    let t = f.time as f64;
                    let lo = frames.partition_point(|g| (g.time as f64) < t - half);
                    let hi = frames.partition_point(|g| (g.time as f64) <= t + half).max(lo + 1);
                    let n = (hi - lo) as f64;
                    let (mx, my) = ((sx[hi] - sx[lo]) / n, (sy[hi] - sy[lo]) / n);
                    Frame {
                        x: (mx + (f.x as f64 - mx) * kx) as f32,
                        y: (my + (f.y as f64 - my) * ky) as f32,
                        ..f.clone()
                    }
                })
                .collect()
        }
    }
}

/// 300 count of circle-aim objects after simulating `played` -> `cand`.
fn simulate_n300(
    bm: &Beatmap,
    rp: &mut Replay,
    sorted: &[Frame],
    model: Model,
    st: &SimSettings,
    played: (f64, f64),
    cand: (f64, f64),
    jump_thresh: f64,
) -> Option<usize> {
    rp.frames = transform(sorted, model, played.0 / cand.0, played.1 / cand.1, st.smooth_ms);
    analyze::analyze(bm, rp, jump_thresh).map(|m| m.n300_aim)
}

/// Candidate areas: widths `min..=max` by `step`, height from `cur`'s aspect ratio.
fn grid(st: &SimSettings, cur: (f64, f64)) -> Option<Vec<(f64, f64)>> {
    let ok = st.step_mm > 0.0
        && st.min_width_mm > 0.0
        && st.max_width_mm >= st.min_width_mm
        && ((st.max_width_mm - st.min_width_mm) / st.step_mm) as usize <= MAX_GRID;
    if !ok {
        return None;
    }
    let aspect = cur.1 / cur.0;
    let n = ((st.max_width_mm - st.min_width_mm) / st.step_mm + 1e-9) as usize;
    Some(
        (0..=n)
            .map(|i| st.min_width_mm + i as f64 * st.step_mm)
            .map(|w| (w, w * aspect))
            .filter(|&(w, h)| key(w, h) != key(cur.0, cur.1))
            .collect(),
    )
}

/// Suggest an area for one model.
///
/// `rows` are `(play index, session)` in time order. `load` returns the
/// beatmap and replay of a play, or `None` when either is missing; it is only
/// called for plays that still have areas to simulate.
pub fn suggest(
    model: Model,
    st: &SimSettings,
    plays: &[Play],
    rows: &[(usize, usize)],
    cur: (f64, f64),
    jump_thresh: f64,
    cache: &mut Cache,
    load: &mut dyn FnMut(&Play) -> Option<(Beatmap, Replay)>,
) -> Suggestion {
    let mut out = Suggestion { label: model.label(), ..Default::default() };
    let Some(cands) = grid(st, cur) else {
        out.detail = "invalid grid settings (check min/max width and step)".into();
        return out;
    };
    let sig = format!("{:?}/{}/{}", model, st.smooth_ms, jump_thresh);
    if cache.sig != sig {
        cache.sig = sig;
        cache.n300.clear();
    }
    let mut points = cands.clone();
    points.push(cur);

    // Simulate what is missing, one play at a time.
    let mut usable: Vec<usize> = Vec::new(); // positions in `rows`
    for (r, &(pi, _)) in rows.iter().enumerate() {
        let p = &plays[pi];
        let missing: Vec<(f64, f64)> = points
            .iter()
            .copied()
            .filter(|&(w, h)| {
                let k = key(w, h);
                !cache.n300.contains_key(&(p.replay_id.clone(), k.0, k.1))
            })
            .collect();
        if !missing.is_empty() {
            let Some((bm, mut rp)) = load(p) else { continue };
            let mut sorted = std::mem::take(&mut rp.frames);
            sorted.sort_by_key(|f| f.time);
            for (w, h) in missing {
                if let Some(n) =
                    simulate_n300(&bm, &mut rp, &sorted, model, st, (p.area_w_mm, p.area_h_mm), (w, h), jump_thresh)
                {
                    let k = key(w, h);
                    cache.n300.insert((p.replay_id.clone(), k.0, k.1), n);
                }
            }
        }
        let kc = key(cur.0, cur.1);
        if cache.n300.contains_key(&(p.replay_id.clone(), kc.0, kc.1)) {
            usable.push(r);
        }
    }
    if usable.len() < st.min_plays {
        out.detail = format!(
            "{} play(s) with a saved replay and beatmap, need {}",
            usable.len(),
            st.min_plays
        );
        return out;
    }

    // Per play and candidate: extra 300s versus the current area.
    let kc = key(cur.0, cur.1);
    let base = |p: &Play| cache.n300[&(p.replay_id.clone(), kc.0, kc.1)] as f64;
    let delta: Vec<Vec<f64>> = usable
        .iter()
        .map(|&r| {
            let p = &plays[rows[r].0];
            cands
                .iter()
                .map(|&(w, h)| {
                    let k = key(w, h);
                    cache.n300.get(&(p.replay_id.clone(), k.0, k.1)).map_or(0.0, |&n| n as f64 - base(p))
                })
                .collect()
        })
        .collect();
    let n_aim: Vec<f64> = usable.iter().map(|&r| plays[rows[r].0].n_aim as f64).collect();

    // Whole sessions are resampled together, like the area gate does.
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    let mut last = usize::MAX;
    for (u, &r) in usable.iter().enumerate() {
        if rows[r].1 != last {
            clusters.push(Vec::new());
            last = rows[r].1;
        }
        clusters.last_mut().unwrap().push(u);
    }
    let gain_of = |members: &mut dyn Iterator<Item = usize>, c: usize| {
        let (mut d, mut n) = (0.0, 0.0);
        for u in members {
            d += delta[u][c];
            n += n_aim[u];
        }
        if n > 0.0 { d / n * 100.0 } else { 0.0 }
    };
    let mut boot: Vec<Vec<f64>> = vec![Vec::with_capacity(BOOT_REPS); cands.len()];
    let mut rng = Rng::new(0x51A7 ^ usable.len() as u64);
    for _ in 0..BOOT_REPS {
        let pick: Vec<usize> = (0..clusters.len()).map(|_| rng.below(clusters.len())).collect();
        for (c, b) in boot.iter_mut().enumerate() {
            b.push(gain_of(&mut pick.iter().flat_map(|&k| clusters[k].iter().copied()), c));
        }
    }

    let mut best: Option<(usize, f64, f64)> = None; // candidate, gain, lower bound
    for (c, b) in boot.iter_mut().enumerate() {
        b.sort_by(|a, b| a.total_cmp(b));
        let gain = gain_of(&mut (0..usable.len()), c);
        let lo = util::percentile(b, 0.025);
        if best.is_none_or(|x| gain > x.1) {
            best = Some((c, gain, lo));
        }
    }
    match best {
        Some((c, gain, lo)) => {
            let name = area_key(cands[c].0, cands[c].1);
            if gain >= st.min_gain_pp && lo > 0.0 {
                out.recommended = Some(name.clone());
                out.detail = format!("{name} mm: {gain:+.2} pp (95% lower bound {lo:+.2} pp)");
            } else {
                out.detail = format!(
                    "keep current. Best was {name} mm at {gain:+.2} pp (lower bound {lo:+.2}); need {:+.2} pp with a bound above 0",
                    st.min_gain_pp
                );
            }
        }
        None => out.detail = "no candidate areas".into(),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames() -> Vec<Frame> {
        (0..40)
            .map(|i| Frame { time: i * 10, x: 100.0 + i as f32 * 5.0 + (i % 2) as f32 * 4.0, y: 150.0, keys: (i % 3) as u32 })
            .collect()
    }

    #[test]
    fn same_area_changes_nothing() {
        for m in Model::ALL {
            let out = transform(&frames(), m, 1.0, 1.0, 50.0);
            for (a, b) in out.iter().zip(frames()) {
                assert!((a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3 && a.keys == b.keys && a.time == b.time);
            }
        }
    }

    #[test]
    fn rescale_scales_about_centre() {
        let f = [Frame { time: 0, x: 356.0, y: 192.0, keys: 0 }];
        let out = transform(&f, Model::Rescale, 0.5, 0.5, 50.0);
        assert_eq!((out[0].x, out[0].y), (306.0, 192.0));
    }

    #[test]
    fn jitter_keeps_smooth_path_and_scales_noise() {
        // A flat path with +-2 px alternating noise: a window of 2 frames averages it out.
        let f: Vec<Frame> = (0..20)
            .map(|i| Frame { time: i * 10, x: 200.0 + if i % 2 == 0 { 2.0 } else { -2.0 }, y: 100.0, keys: 0 })
            .collect();
        let out = transform(&f, Model::Jitter, 2.0, 2.0, 30.0);
        let same = transform(&f, Model::Jitter, 1.0, 1.0, 30.0);
        let spread = |v: &[Frame]| v[5..15].iter().map(|f| (f.x as f64 - 200.0).abs()).sum::<f64>();
        assert!(spread(&out) > spread(&same) * 1.5, "jitter should grow");
        assert!(out.iter().all(|f| f.y == 100.0));
    }

    #[test]
    fn bad_grid_is_reported() {
        let st = SimSettings { step_mm: 0.0, ..SimSettings::default() };
        let s = suggest(Model::Rescale, &st, &[], &[], (100.0, 60.0), 2.0, &mut Cache::default(), &mut |_| None);
        assert!(s.detail.contains("invalid"));
    }

    #[test]
    fn grid_skips_current_and_keeps_aspect() {
        let st = SimSettings { min_width_mm: 90.0, max_width_mm: 110.0, step_mm: 10.0, ..SimSettings::default() };
        let g = grid(&st, (100.0, 50.0)).unwrap();
        assert_eq!(g, vec![(90.0, 45.0), (110.0, 55.0)]);
    }
}
