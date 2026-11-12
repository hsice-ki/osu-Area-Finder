//! Walk-forward backtest of both predictors over every past play.
//!
//! Plays are grouped into sessions by time gap. Every prediction for a
//! session is made only from plays in earlier sessions, so nothing from the
//! session being predicted (or anything later) can leak in.

use crate::predict::{self, Ridge};
use crate::store::Play;
use crate::util::{self, Rng};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct Config {
    /// A gap longer than this between plays starts a new session.
    pub session_gap_min: f64,
    /// Plays with fewer circle-aim objects are too noisy and are left out.
    pub min_aim: usize,
    /// EWMA weight of the newest play in the baseline.
    pub alpha: f64,
    /// Ridge penalty of the candidate model.
    pub lambda: f64,
    /// The candidate predicts only after this many training plays.
    pub min_train: usize,
    pub bootstrap_reps: usize,
    pub seed: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            session_gap_min: 60.0,
            min_aim: 10,
            alpha: 0.1,
            lambda: 10.0,
            min_train: 20,
            bootstrap_reps: 2000,
            seed: 0x05EED,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlayPred {
    /// Index into the slice of plays given to `run`.
    pub idx: usize,
    pub session: usize,
    pub actual: f64,
    pub b0: Option<f64>,
    pub c1: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionRow {
    pub session: usize,
    pub start_utc: String,
    pub area: String,
    pub n_plays: usize,
    pub n_aim: usize,
    pub actual_acc300: f64,
    pub actual_norm_err: f64,
    pub pred_b0: Option<f64>,
    pub pred_c1: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Backtest {
    /// One entry per eligible play, in time order.
    pub preds: Vec<PlayPred>,
    pub sessions: Vec<SessionRow>,
}

pub fn run(plays: &[Play], cfg: &Config) -> Backtest {
    let mut order: Vec<usize> = (0..plays.len()).filter(|&i| plays[i].n_aim >= cfg.min_aim).collect();
    order.sort_by_key(|&i| (plays[i].timestamp, i));

    let gap = (cfg.session_gap_min * 60.0) as i64;
    let mut preds: Vec<PlayPred> = Vec::with_capacity(order.len());
    let mut session = 0;
    for (n, &i) in order.iter().enumerate() {
        if n > 0 && plays[i].timestamp - plays[order[n - 1]].timestamp > gap {
            session += 1;
        }
        preds.push(PlayPred { idx: i, session, actual: plays[i].acc300, b0: None, c1: None });
    }

    let mut sessions = Vec::new();
    let mut start = 0;
    while start < preds.len() {
        let s = preds[start].session;
        let end = start + preds[start..].iter().take_while(|p| p.session == s).count();

        // Everything before `start` is from earlier sessions.
        let hist: Vec<f64> = preds[..start].iter().map(|p| p.actual).collect();
        let b0 = predict::ewma(&hist, cfg.alpha);
        let mut c1_model = None;
        if b0.is_some() {
            let train: Vec<&PlayPred> = preds[..start].iter().filter(|p| p.b0.is_some()).collect();
            if train.len() >= cfg.min_train {
                let x: Vec<Vec<f64>> =
                    train.iter().map(|p| predict::features(&plays[p.idx], p.b0.unwrap())).collect();
                let y: Vec<f64> = train.iter().map(|p| p.actual).collect();
                c1_model = Ridge::fit(&x, &y, cfg.lambda);
            }
        }
        for p in &mut preds[start..end] {
            p.b0 = b0;
            p.c1 = c1_model.as_ref().map(|m| m.predict(&predict::features(&plays[p.idx], b0.unwrap())));
        }

        let grp = &preds[start..end];
        let n_aim: usize = grp.iter().map(|p| plays[p.idx].n_aim).sum();
        let wsum = |f: &dyn Fn(&PlayPred) -> f64| {
            grp.iter().map(|p| f(p) * plays[p.idx].n_aim as f64).sum::<f64>() / n_aim as f64
        };
        sessions.push(SessionRow {
            session: s,
            start_utc: util::iso(plays[grp[0].idx].timestamp),
            area: plays[grp[grp.len() - 1].idx].area_key(),
            n_plays: grp.len(),
            n_aim,
            actual_acc300: wsum(&|p| p.actual),
            actual_norm_err: wsum(&|p| plays[p.idx].norm_err),
            pred_b0: b0.map(|_| wsum(&|p| p.b0.unwrap())),
            pred_c1: c1_model.as_ref().map(|_| wsum(&|p| p.c1.unwrap())),
        });
        start = end;
    }
    Backtest { preds, sessions }
}

/// Head-to-head accuracy of the two predictors. Errors are in percentage points.
#[derive(Clone, Debug, Serialize)]
pub struct Comparison {
    pub n_plays: usize,
    pub n_sessions: usize,
    /// Plays (and their sessions) where both predictors made a prediction.
    pub n_paired: usize,
    pub n_sessions_paired: usize,
    pub mae_b0_pp: Option<f64>,
    pub mae_c1_pp: Option<f64>,
    /// MAE(C1) - MAE(B0); negative means the candidate is better.
    pub diff_pp: Option<f64>,
    /// 95% interval of `diff_pp` from a bootstrap that resamples whole sessions.
    pub ci_lo_pp: Option<f64>,
    pub ci_hi_pp: Option<f64>,
    /// Slope of actual on C1's prediction; 1.0 is perfectly calibrated.
    pub calib_slope: Option<f64>,
    pub session_mae_b0_pp: Option<f64>,
    pub session_mae_c1_pp: Option<f64>,
}

pub fn compare(bt: &Backtest, cfg: &Config) -> Comparison {
    // (session, |err B0|, |err C1|, C1 prediction, actual) in percentage points
    let paired: Vec<(usize, f64, f64, f64, f64)> = bt
        .preds
        .iter()
        .filter_map(|p| {
            let (b0, c1) = (p.b0?, p.c1?);
            Some((p.session, (b0 - p.actual).abs() * 100.0, (c1 - p.actual).abs() * 100.0, c1, p.actual))
        })
        .collect();
    let mut cmp = Comparison {
        n_plays: bt.preds.len(),
        n_sessions: bt.sessions.len(),
        n_paired: paired.len(),
        n_sessions_paired: 0,
        mae_b0_pp: None,
        mae_c1_pp: None,
        diff_pp: None,
        ci_lo_pp: None,
        ci_hi_pp: None,
        calib_slope: None,
        session_mae_b0_pp: None,
        session_mae_c1_pp: None,
    };
    if paired.is_empty() {
        return cmp;
    }
    let n = paired.len() as f64;
    let mae_b0 = paired.iter().map(|p| p.1).sum::<f64>() / n;
    let mae_c1 = paired.iter().map(|p| p.2).sum::<f64>() / n;
    cmp.mae_b0_pp = Some(mae_b0);
    cmp.mae_c1_pp = Some(mae_c1);
    cmp.diff_pp = Some(mae_c1 - mae_b0);

    // Per-session sums so the bootstrap can resample sessions as units:
    // plays inside one session are not independent.
    let mut clusters: Vec<(usize, f64, f64)> = Vec::new(); // (count, sum b0, sum c1)
    let mut last = usize::MAX;
    for p in &paired {
        if p.0 != last {
            clusters.push((0, 0.0, 0.0));
            last = p.0;
        }
        let c = clusters.last_mut().unwrap();
        c.0 += 1;
        c.1 += p.1;
        c.2 += p.2;
    }
    cmp.n_sessions_paired = clusters.len();
    if clusters.len() >= 2 {
        let mut rng = Rng::new(cfg.seed);
        let mut diffs: Vec<f64> = (0..cfg.bootstrap_reps.max(1))
            .map(|_| {
                let (mut cnt, mut sb, mut sc) = (0usize, 0.0, 0.0);
                for _ in 0..clusters.len() {
                    let c = clusters[rng.below(clusters.len())];
                    cnt += c.0;
                    sb += c.1;
                    sc += c.2;
                }
                (sc - sb) / cnt as f64
            })
            .collect();
        diffs.sort_by(|a, b| a.total_cmp(b));
        cmp.ci_lo_pp = Some(util::percentile(&diffs, 0.025));
        cmp.ci_hi_pp = Some(util::percentile(&diffs, 0.975));
    }

    let mp = paired.iter().map(|p| p.3).sum::<f64>() / n;
    let ma = paired.iter().map(|p| p.4).sum::<f64>() / n;
    let var = paired.iter().map(|p| (p.3 - mp).powi(2)).sum::<f64>();
    if var > 1e-12 {
        cmp.calib_slope = Some(paired.iter().map(|p| (p.3 - mp) * (p.4 - ma)).sum::<f64>() / var);
    }

    let sess: Vec<(f64, f64)> = bt
        .sessions
        .iter()
        .filter_map(|s| {
            Some((
                (s.pred_b0? - s.actual_acc300).abs() * 100.0,
                (s.pred_c1? - s.actual_acc300).abs() * 100.0,
            ))
        })
        .collect();
    if !sess.is_empty() {
        cmp.session_mae_b0_pp = Some(sess.iter().map(|s| s.0).sum::<f64>() / sess.len() as f64);
        cmp.session_mae_c1_pp = Some(sess.iter().map(|s| s.1).sum::<f64>() / sess.len() as f64);
    }
    cmp
}
