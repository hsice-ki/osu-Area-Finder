//! Turns the bytes of one `.osr` file into a logged play.

use crate::beatmap::{self, SongIndex};
use crate::store::Play;
use crate::{analyze, replay, util};
use std::collections::HashSet;

pub enum Outcome {
    Added(Box<Play>),
    /// Already in the play log.
    Duplicate,
    /// The replay is fine but its beatmap is not in the Songs index.
    NoMap,
    /// Another game mode, or relax/autopilot/auto.
    Skipped,
    /// Not a readable replay.
    Bad(String),
}

/// How many replays of a batch ended in each outcome.
#[derive(Default)]
pub struct Counts {
    pub added: usize,
    pub duplicate: usize,
    pub no_map: usize,
    pub skipped: usize,
    /// Unreadable files, including ones that could not be read from disk.
    pub bad: usize,
}

impl Counts {
    /// Tally one outcome. Returns the play to log, if there is one.
    pub fn record(&mut self, outcome: Outcome) -> Option<Box<Play>> {
        match outcome {
            Outcome::Added(p) => {
                self.added += 1;
                Some(p)
            }
            Outcome::Duplicate => {
                self.duplicate += 1;
                None
            }
            Outcome::NoMap => {
                self.no_map += 1;
                None
            }
            Outcome::Skipped => {
                self.skipped += 1;
                None
            }
            Outcome::Bad(_) => {
                self.bad += 1;
                None
            }
        }
    }
}

/// MD5 of the replay file, used as its identity in the play log.
pub fn replay_id(bytes: &[u8]) -> String {
    beatmap::md5_hex(bytes)
}

pub fn ingest_bytes(
    bytes: &[u8],
    index: &SongIndex,
    area_mm: (f64, f64),
    jump_thresh: f64,
    seen: &HashSet<String>,
) -> Outcome {
    let id = replay_id(bytes);
    if seen.contains(&id) {
        return Outcome::Duplicate;
    }
    let rp = match replay::parse(bytes) {
        Ok(r) => r,
        Err(e) => return Outcome::Bad(format!("{e:#}")),
    };
    if rp.mode != 0 || rp.mods & analyze::MODS_NOT_PLAYED != 0 {
        return Outcome::Skipped;
    }
    let Some(map_path) = index.map.get(&rp.beatmap_md5.to_ascii_lowercase()) else {
        return Outcome::NoMap;
    };
    let text = match std::fs::read(map_path) {
        Ok(t) => t,
        Err(e) => return Outcome::Bad(format!("reading {}: {e}", map_path.display())),
    };
    let bm = match beatmap::parse(&String::from_utf8_lossy(&text)) {
        Ok(b) => b,
        Err(e) => return Outcome::Bad(format!("{e:#}")),
    };
    if bm.mode != 0 {
        return Outcome::Skipped;
    }
    let Some(m) = analyze::analyze(&bm, &rp, jump_thresh) else {
        return Outcome::Bad("replay has no cursor data".into());
    };
    Outcome::Added(Box::new(Play {
        replay_id: id,
        beatmap_md5: rp.beatmap_md5.clone(),
        timestamp: rp.timestamp,
        time_utc: util::iso(rp.timestamp),
        player: rp.player.clone(),
        title: format!("{} - {}", bm.artist, bm.title),
        version: bm.version.clone(),
        mods: rp.mods,
        lazer: rp.is_lazer(),
        area_w_mm: area_mm.0,
        area_h_mm: area_mm.1,
        n_objects: m.n_objects,
        n_aim: m.n_aim,
        n300_aim: m.n300_aim,
        n_miss_aim: m.n_miss_aim,
        acc300: m.acc300,
        norm_err: m.norm_err,
        cs: m.cs,
        od: m.od,
        ar: m.ar,
        bpm: m.bpm,
        radius: m.radius,
        jump_mean: m.jump_mean,
        jump_p90: m.jump_p90,
        vel_mean: m.vel_mean,
    }))
}
