//! Backtest + both gates in one call, and writing the result files.

use crate::backtest::{self, Backtest, Comparison, Config};
use crate::gate::{self, AreaDecision, PredictorDecision, Thresholds};
use crate::store::Play;
use crate::{predict, report, util};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub struct Evaluation {
    pub bt: Backtest,
    pub cmp: Comparison,
    pub predictor: PredictorDecision,
    pub area: AreaDecision,
    /// Baseline expectation for the next session's 300 rate.
    pub next: Option<f64>,
}

pub fn evaluate(plays: &[Play], cfg: &Config, th: &Thresholds) -> Evaluation {
    let bt = backtest::run(plays, cfg);
    let cmp = backtest::compare(&bt, cfg);
    let predictor = gate::predictor_gate(&cmp, th);
    let area = gate::area_gate(plays, &bt, cfg, th, predictor.pass);
    let hist: Vec<f64> = bt.preds.iter().map(|p| p.actual).collect();
    let next = predict::ewma(&hist, cfg.alpha);
    Evaluation { bt, cmp, predictor, area, next }
}

impl Evaluation {
    pub fn summary(&self) -> String {
        report::summary(&self.bt, &self.predictor, &self.area, self.next)
    }
}

fn write(dir: &Path, name: &str, body: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Writes `sessions.csv` into `data` and today's report into `reports`.
pub fn write_report(ev: &Evaluation, data: &Path, reports: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(data)?;
    let mut w = csv::Writer::from_path(data.join("sessions.csv"))?;
    for s in &ev.bt.sessions {
        w.serialize(s)?;
    }
    w.flush()?;
    let date = util::date(util::now_unix());
    let md = report::markdown(&date, &ev.bt, &ev.cmp, &ev.predictor, &ev.area, ev.next);
    write(reports, &format!("backtest_{date}.md"), &md)
}

/// Writes today's decision record into `decisions`.
pub fn write_decision(ev: &Evaluation, cfg: &Config, th: &Thresholds, decisions: &Path) -> Result<PathBuf> {
    let date = util::date(util::now_unix());
    let rec = report::DecisionRecord {
        date: date.clone(),
        config: cfg,
        thresholds: th,
        comparison: &ev.cmp,
        predictor: &ev.predictor,
        area: &ev.area,
        next_session_baseline: ev.next,
    };
    write(decisions, &format!("decision_{date}.json"), &serde_json::to_string_pretty(&rec)?)
}
