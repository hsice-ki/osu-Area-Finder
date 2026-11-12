//! Markdown report and JSON decision record.

use crate::backtest::{Backtest, Comparison, Config};
use crate::gate::{AreaDecision, Check, PredictorDecision, Thresholds};
use serde::Serialize;
use std::fmt::Write;

#[derive(Serialize)]
pub struct DecisionRecord<'a> {
    pub date: String,
    pub config: &'a Config,
    pub thresholds: &'a Thresholds,
    pub comparison: &'a Comparison,
    pub predictor: &'a PredictorDecision,
    pub area: &'a AreaDecision,
    /// Baseline expectation for the next session's 300 rate (0 to 1).
    pub next_session_baseline: Option<f64>,
}

fn pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.2}%", x * 100.0)).unwrap_or_else(|| "n/a".into())
}

fn pp(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "n/a".into())
}

fn checks(out: &mut String, list: &[Check]) {
    for c in list {
        let _ = writeln!(out, "- {} **{}**: {}", if c.pass { "PASS" } else { "FAIL" }, c.name, c.detail);
    }
}

/// The short text printed by `decide`.
pub fn summary(bt: &Backtest, pd: &PredictorDecision, ad: &AreaDecision, next: Option<f64>) -> String {
    let mut s = String::new();
    if let Some(last) = bt.sessions.last() {
        let _ = writeln!(
            s,
            "Last session ({}, {} plays, {} circle-aim objects):",
            last.start_utc, last.n_plays, last.n_aim
        );
        let _ = writeln!(
            s,
            "  actual 300 rate {}   cursor error {:.3} radii",
            pct(Some(last.actual_acc300)),
            last.actual_norm_err
        );
        let _ = writeln!(s, "  predicted: baseline {}   candidate {}", pct(last.pred_b0), pct(last.pred_c1));
    }
    let _ = writeln!(
        s,
        "Predictor: {}",
        if pd.pass { "candidate model (C1) is now trusted" } else { "keep the baseline (B0)" }
    );
    for c in pd.checks.iter().filter(|c| !c.pass) {
        let _ = writeln!(s, "  - {}: {}", c.name, c.detail);
    }
    match &ad.recommended {
        Some(a) => {
            let _ = writeln!(s, "Tablet area: CHANGE from {} mm to {} mm", ad.current, a);
        }
        None => {
            let _ = writeln!(s, "Tablet area: keep {} mm", ad.current);
            for c in ad.checks.iter().filter(|c| !c.pass) {
                let _ = writeln!(s, "  - {}: {}", c.name, c.detail);
            }
        }
    }
    let _ = writeln!(s, "Baseline expectation for the next session: {}", pct(next));
    s
}

pub fn markdown(
    date: &str,
    bt: &Backtest,
    cmp: &Comparison,
    pd: &PredictorDecision,
    ad: &AreaDecision,
    next: Option<f64>,
) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "# Circle-aim backtest, {date}\n");
    let _ = writeln!(o, "## Decision\n");
    let _ = writeln!(o, "```\n{}```\n", summary(bt, pd, ad, next));

    let _ = writeln!(o, "## Predictor comparison\n");
    let _ = writeln!(
        o,
        "{} plays in {} sessions; {} plays in {} sessions were scored by both predictors.\n",
        cmp.n_plays, cmp.n_sessions, cmp.n_paired, cmp.n_sessions_paired
    );
    let _ = writeln!(o, "| Measure (percentage points) | Baseline B0 | Candidate C1 |");
    let _ = writeln!(o, "|---|---|---|");
    let _ = writeln!(o, "| Mean absolute error per map | {} | {} |", pp(cmp.mae_b0_pp), pp(cmp.mae_c1_pp));
    let _ = writeln!(
        o,
        "| Mean absolute error per session | {} | {} |\n",
        pp(cmp.session_mae_b0_pp),
        pp(cmp.session_mae_c1_pp)
    );
    let _ = writeln!(
        o,
        "Error change C1 - B0: {} pp, 95% interval {} to {} pp. Calibration slope: {}.\n",
        pp(cmp.diff_pp),
        pp(cmp.ci_lo_pp),
        pp(cmp.ci_hi_pp),
        pp(cmp.calib_slope)
    );
    let _ = writeln!(o, "### Predictor gate\n");
    checks(&mut o, &pd.checks);

    let _ = writeln!(o, "\n## Tablet area gate\n");
    let _ = writeln!(o, "Current area: {} mm.\n", ad.current);
    checks(&mut o, &ad.checks);
    if !ad.candidates.is_empty() {
        let _ = writeln!(o, "\n| Area (mm) | Plays | Predicted gain (pp) | 95% interval (pp) |");
        let _ = writeln!(o, "|---|---|---|---|");
        for c in &ad.candidates {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} to {} |",
                c.area,
                c.n_plays,
                pp(c.gain_pp),
                pp(c.ci_lo_pp),
                pp(c.ci_hi_pp)
            );
        }
        let _ = writeln!(
            o,
            "\nArea changes happen at particular times, so an area effect can be mixed up with getting better or worse over time. The trailing-accuracy feature only partly controls for that."
        );
    }

    let _ = writeln!(o, "\n## Sessions (latest 30)\n");
    let _ = writeln!(o, "| # | Start (UTC) | Area | Plays | Aim objects | Actual 300 rate | Cursor error | B0 | C1 |");
    let _ = writeln!(o, "|---|---|---|---|---|---|---|---|---|");
    let skip = bt.sessions.len().saturating_sub(30);
    for s in &bt.sessions[skip..] {
        let _ = writeln!(
            o,
            "| {} | {} | {} | {} | {} | {} | {:.3} | {} | {} |",
            s.session + 1,
            s.start_utc,
            s.area,
            s.n_plays,
            s.n_aim,
            pct(Some(s.actual_acc300)),
            s.actual_norm_err,
            pct(s.pred_b0),
            pct(s.pred_c1)
        );
    }
    o
}
