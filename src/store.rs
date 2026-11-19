//! The on-disk play log (`data/plays.csv`), one row per ingested replay.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Play {
    /// MD5 of the `.osr` file; used to skip replays that were already ingested.
    pub replay_id: String,
    pub beatmap_md5: String,
    /// Unix seconds when the play was set.
    pub timestamp: i64,
    pub time_utc: String,
    pub player: String,
    pub title: String,
    pub version: String,
    pub mods: u32,
    pub lazer: bool,
    /// Tablet area in use for this play, in millimetres.
    pub area_w_mm: f64,
    pub area_h_mm: f64,
    pub n_objects: usize,
    pub n_aim: usize,
    pub n300_aim: usize,
    pub n_miss_aim: usize,
    pub acc300: f64,
    pub norm_err: f64,
    pub cs: f64,
    pub od: f64,
    pub ar: f64,
    pub bpm: f64,
    pub radius: f64,
    pub jump_mean: f64,
    pub jump_p90: f64,
    pub vel_mean: f64,
}

impl Play {
    pub fn area_key(&self) -> String {
        area_key(self.area_w_mm, self.area_h_mm)
    }
}

pub fn area_key(w: f64, h: f64) -> String {
    format!("{w:.2}x{h:.2}")
}

/// Parse `WIDTHxHEIGHT` in millimetres, e.g. `100x62.5`.
pub fn parse_area(s: &str) -> Result<(f64, f64)> {
    let (w, h) = s
        .to_ascii_lowercase()
        .split_once('x')
        .map(|(w, h)| (w.trim().to_string(), h.trim().to_string()))
        .context("area must look like WIDTHxHEIGHT in mm, e.g. 100x62.5")?;
    let (w, h): (f64, f64) = (w.parse()?, h.parse()?);
    anyhow::ensure!(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite(), "area must be positive");
    Ok((w, h))
}

pub fn load(path: &Path) -> Result<Vec<Play>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut rdr = csv::Reader::from_path(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    for rec in rdr.deserialize() {
        out.push(rec.with_context(|| format!("bad row in {}", path.display()))?);
    }
    Ok(out)
}

pub fn save(path: &Path, plays: &[Play]) -> Result<()> {
    let mut w = csv::Writer::from_path(path).with_context(|| format!("writing {}", path.display()))?;
    for p in plays {
        w.serialize(p)?;
    }
    w.flush()?;
    Ok(())
}

/// Replay files already handled (`data/seen_replays.csv`): path, size, mtime.
pub fn load_seen(path: &Path) -> Result<HashMap<PathBuf, (u64, u64)>> {
    let mut seen = HashMap::new();
    if path.exists() {
        let mut rdr = csv::ReaderBuilder::new().has_headers(false).from_path(path)?;
        for rec in rdr.records().flatten() {
            if let (Some(p), Some(Ok(s)), Some(Ok(t))) =
                (rec.get(0), rec.get(1).map(str::parse), rec.get(2).map(str::parse))
            {
                seen.insert(PathBuf::from(p), (s, t));
            }
        }
    }
    Ok(seen)
}

pub fn save_seen(path: &Path, seen: &HashMap<PathBuf, (u64, u64)>) -> Result<()> {
    let mut w = csv::WriterBuilder::new().has_headers(false).from_path(path)?;
    for (p, (s, t)) in seen {
        w.write_record([p.to_string_lossy().as_ref(), &s.to_string(), &t.to_string()])?;
    }
    w.flush()?;
    Ok(())
}
