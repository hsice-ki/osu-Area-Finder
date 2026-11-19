//! The two decisions: which predictor is trusted, and whether the tablet
//! area recommendation changes.

use crate::backtest::{Backtest, Comparison, Config};
use crate::predict::{self, Ridge, AREA_COLS};
use crate::store::{area_key, Play};
use crate::util::{self, Rng};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct Thresholds {
    /// Plays where both predictors were scored.
    pub min_paired_plays: usize,
    /// Required MAE improvement of the candidate, in percentage points.
    pub min_improve_pp: f64,
    pub slope_lo: f64,
    pub slope_hi: f64,
    /// Plays needed on an area before it can be compared.
    pub min_plays_per_area: usize,
    /// Required predicted accuracy gain of a new area, in percentage points.
    pub min_area_gain_pp: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            min_paired_plays: 30,
            min_improve_pp: 1.0,
            slope_lo: 0.8,
            slope_hi: 1.2,
            min_plays_per_area: 10,
            min_area_gain_pp: 1.0,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub pass: bool,
    pub detail: String,
}

fn check(name: &str, pass: bool, detail: String) -> Check {
    Check { name: name.to_string(), pass, detail }
}

#[derive(Clone, Debug, Serialize)]
pub struct PredictorDecision {
    /// "C1" if the candidate passed every check, otherwise "B0".
    pub active: String,
    pub pass: bool,
    pub checks: Vec<Check>,
}

pub fn predictor_gate(cmp: &Comparison, th: &Thresholds) -> PredictorDecision {
    let mut checks = vec![check(
        "enough backtested plays",
        cmp.n_paired >= th.min_paired_plays,
        format!("{} scored by both predictors, need {}", cmp.n_paired, th.min_paired_plays),
    )];
    checks.push(match cmp.diff_pp {
        Some(d) => check(
            "candidate is more accurate",
            -d >= th.min_improve_pp,
            format!("error changes by {d:+.2} pp, need {:+.2} pp or better", -th.min_improve_pp),
        ),
        None => check("candidate is more accurate", false, "no paired predictions yet".into()),
    });
    checks.push(match (cmp.ci_lo_pp, cmp.ci_hi_pp) {
        (Some(lo), Some(hi)) => check(
            "improvement is not chance",
            hi < 0.0,
            format!("95% interval of the error change is {lo:+.2} to {hi:+.2} pp, must be entirely below 0"),
        ),
        _ => check("improvement is not chance", false, "needs at least 2 scored sessions".into()),
    });
    checks.push(match cmp.calib_slope {
        Some(s) => check(
            "candidate is calibrated",
            s >= th.slope_lo && s <= th.slope_hi,
            format!("slope {s:.2}, allowed {:.2} to {:.2}", th.slope_lo, th.slope_hi),
        ),
        None => check("candidate is calibrated", false, "cannot be measured yet".into()),
    });
    let pass = checks.iter().all(|c| c.pass);
    PredictorDecision { active: if pass { "C1" } else { "B0" }.to_string(), pass, checks }
}

#[derive(Clone, Debug, Serialize)]
pub struct AreaCandidate {
    pub area: String,
    pub n_plays: usize,
    /// Predicted change in 300 rate versus the current area, percentage points.
    pub gain_pp: Option<f64>,
    pub ci_lo_pp: Option<f64>,
    pub ci_hi_pp: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AreaDecision {
    pub current: String,
    /// Set only when every check passed.
    pub recommended: Option<String>,
    pub checks: Vec<Check>,
    pub candidates: Vec<AreaCandidate>,
}

/// (play index, B0 value, actual) rows -> predicted gain of each candidate
/// area over `cur`, averaged over the same set of maps.
fn area_gains(
    rows: &[(usize, f64, f64)],
    plays: &[Play],
    cur: (f64, f64),
    cands: &[(f64, f64)],
    lambda: f64,
) -> Option<Vec<f64>> {
    let x: Vec<Vec<f64>> = rows.iter().map(|r| predict::features(&plays[r.0], r.1)).collect();
    let y: Vec<f64> = rows.iter().map(|r| r.2).collect();
    let model = Ridge::fit(&x, &y, lambda)?;
    if !AREA_COLS.iter().any(|&c| model.uses(c)) {
        return None;
    }
    let mean_with = |a: (f64, f64)| {
        rows.iter()
            .map(|r| model.predict_raw(&predict::features_with_area(&plays[r.0], r.1, a.0, a.1)))
            .sum::<f64>()
            / rows.len() as f64
    };
    let base = mean_with(cur);
    Some(cands.iter().map(|&a| (mean_with(a) - base) * 100.0).collect())
}

/// Session-clustered bootstrap of `area_gains`, refitting the model each time.
/// Returns, per candidate, the resampled gains (unsorted).
fn bootstrap_gains(
    rows: &[(usize, f64, f64)],
    sess: &[usize],
    plays: &[Play],
    cur: (f64, f64),
    cands: &[(f64, f64)],
    cfg: &Config,
) -> Vec<Vec<f64>> {
    let mut clusters: Vec<Vec<(usize, f64, f64)>> = Vec::new();
    let mut last = usize::MAX;
    for (r, &s) in rows.iter().zip(sess) {
        if s != last {
            clusters.push(Vec::new());
            last = s;
        }
        clusters.last_mut().unwrap().push(*r);
    }
    let mut boot: Vec<Vec<f64>> = vec![Vec::new(); cands.len()];
    let mut rng = Rng::new(cfg.seed ^ 0xA2EA);
    for _ in 0..cfg.bootstrap_reps.clamp(1, 1000) {
        let sample: Vec<(usize, f64, f64)> = (0..clusters.len())
            .flat_map(|_| clusters[rng.below(clusters.len())].iter().copied())
            .collect();
        if let Some(g) = area_gains(&sample, plays, cur, cands, cfg.lambda) {
            for (b, v) in boot.iter_mut().zip(g) {
                b.push(v);
            }
        }
    }
    boot
}

pub fn area_gate(
    plays: &[Play],
    bt: &Backtest,
    cfg: &Config,
    th: &Thresholds,
    predictor_pass: bool,
) -> AreaDecision {
    // Only areas that were actually played on are ever compared: the model
    // is not trusted to extrapolate to an area with no data.
    let mut areas: BTreeMap<String, (usize, f64, f64)> = BTreeMap::new();
    for p in &bt.preds {
        let pl = &plays[p.idx];
        let e = areas.entry(pl.area_key()).or_insert((0, pl.area_w_mm, pl.area_h_mm));
        e.0 += 1;
    }
    let latest = bt
        .preds
        .last()
        .map(|p| &plays[p.idx])
        .or_else(|| plays.iter().max_by_key(|p| p.timestamp));
    let (current, cur) = match latest {
        Some(p) => (p.area_key(), (p.area_w_mm, p.area_h_mm)),
        None => ("unknown".to_string(), (0.0, 0.0)),
    };

    let mut checks = vec![check(
        "predictor gate passed",
        predictor_pass,
        if predictor_pass {
            "the candidate predictor is trusted".into()
        } else {
            "the candidate predictor has not beaten the baseline, so its view of area is not trusted".into()
        },
    )];
    let qualified: Vec<(&String, &(usize, f64, f64))> =
        areas.iter().filter(|(_, v)| v.0 >= th.min_plays_per_area).collect();
    let cur_ok = qualified.iter().any(|(k, _)| **k == current);
    checks.push(check(
        "area has varied",
        qualified.len() >= 2 && cur_ok,
        format!(
            "{} area(s) logged, {} with at least {} plays{}",
            areas.len(),
            qualified.len(),
            th.min_plays_per_area,
            if !cur_ok && !areas.is_empty() { "; the current area is not one of them" } else { "" }
        ),
    ));

    let mut candidates: Vec<AreaCandidate> = areas
        .iter()
        .filter(|(k, _)| **k != current)
        .map(|(k, v)| AreaCandidate { area: k.clone(), n_plays: v.0, gain_pp: None, ci_lo_pp: None, ci_hi_pp: None })
        .collect();
    let mut recommended = None;

    if checks.iter().all(|c| c.pass) {
        let cand_keys: Vec<&String> = qualified.iter().map(|(k, _)| *k).filter(|k| **k != current).collect();
        let cands: Vec<(f64, f64)> = cand_keys.iter().map(|k| (areas[*k].1, areas[*k].2)).collect();
        let rows: Vec<(usize, f64, f64)> =
            bt.preds.iter().filter_map(|p| Some((p.idx, p.b0?, p.actual))).collect();
        let sess: Vec<usize> = bt.preds.iter().filter(|p| p.b0.is_some()).map(|p| p.session).collect();

        if let Some(point) = area_gains(&rows, plays, cur, &cands, cfg.lambda) {
            let mut boot = bootstrap_gains(&rows, &sess, plays, cur, &cands, cfg);
            let mut best: Option<(usize, f64, f64)> = None;
            for (i, key) in cand_keys.iter().enumerate() {
                boot[i].sort_by(|a, b| a.total_cmp(b));
                // A resample with a single area gives no estimate; too many
                // of those means the interval cannot be trusted.
                let enough = boot[i].len() * 10 >= cfg.bootstrap_reps.clamp(1, 1000) * 9;
                let (lo, hi) = if enough {
                    (Some(util::percentile(&boot[i], 0.025)), Some(util::percentile(&boot[i], 0.975)))
                } else {
                    (None, None)
                };
                if let Some(c) = candidates.iter_mut().find(|c| c.area == **key) {
                    c.gain_pp = Some(point[i]);
                    c.ci_lo_pp = lo;
                    c.ci_hi_pp = hi;
                }
                if let Some(lo) = lo {
                    if best.is_none_or(|b| point[i] > b.1) {
                        best = Some((i, point[i], lo));
                    }
                }
            }
            match best {
                Some((i, gain, lo)) => {
                    let pass = gain >= th.min_area_gain_pp && lo > 0.0;
                    checks.push(check(
                        "another area is predicted to be better",
                        pass,
                        format!(
                            "best is {} at {gain:+.2} pp (95% lower bound {lo:+.2} pp); need {:+.2} pp with a lower bound above 0",
                            cand_keys[i], th.min_area_gain_pp
                        ),
                    ));
                    if pass {
                        recommended = Some(area_key(cands[i].0, cands[i].1));
                    }
                }
                None => checks.push(check(
                    "another area is predicted to be better",
                    false,
                    "not enough data to put an interval on any area's effect".into(),
                )),
            }
        } else {
            checks.push(check(
                "another area is predicted to be better",
                false,
                "the model could not estimate an area effect".into(),
            ));
        }
    }
    AreaDecision { current, recommended, checks, candidates }
}
