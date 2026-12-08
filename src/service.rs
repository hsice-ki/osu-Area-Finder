//! The background service: watches osu! and the tablet driver, saves and
//! ingests every new replay, and keeps the decision up to date.
//!
//! `Service::tick` does one pass and is called on a timer by whoever hosts
//! the service (the tray app or `osu-area service`).

use crate::backtest;
use crate::beatmap::{self, SongIndex};
use crate::config::Config;
use crate::gate::Thresholds;
use crate::ingest::{self, Outcome};
use crate::osu::{self, OsuDirs};
use crate::otd::{self, TabletArea};
use crate::simulate::{self, Model};
use crate::store::{self, Play};
use crate::{pipeline, util};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What is running right now.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    /// Path of the running osu! executable.
    pub osu_exe: Option<PathBuf>,
    /// Path of the running OpenTabletDriver daemon.
    pub otd_daemon: Option<PathBuf>,
}

/// Looks at the process list.
pub struct SystemProbe {
    sys: Option<sysinfo::System>,
}

impl Default for SystemProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemProbe {
    pub fn new() -> Self {
        SystemProbe { sys: sysinfo::System::new().ok() }
    }

    pub fn probe(&mut self) -> Probe {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
        let Some(sys) = self.sys.as_mut() else { return Probe::default() };
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
        let mut p = Probe::default();
        for proc_ in sys.processes().values() {
            let name = proc_.name().to_string_lossy();
            let exe = || proc_.exe().map(Path::to_path_buf).filter(|e| e.parent().is_some());
            if p.osu_exe.is_none() && osu::is_osu_process(&name) {
                p.osu_exe = exe();
            } else if p.otd_daemon.is_none() && otd::is_daemon_process(&name) {
                p.otd_daemon = exe();
            }
        }
        p
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub osu_running: bool,
    pub osu_dir: Option<PathBuf>,
    pub lazer: bool,
    pub otd_running: bool,
    /// Tablet area used for new plays, in mm.
    pub area: Option<(f64, f64)>,
    /// Where `area` came from: "tablet driver", "last play" or "config".
    pub area_source: &'static str,
    pub plays: usize,
    /// Replays copied into the archive since the service started.
    pub saved_replays: usize,
    /// Replays whose beatmap has not been found yet.
    pub waiting_for_map: usize,
    /// Text of the latest decision.
    pub decision: String,
    /// Area the gate recommends switching to, if any.
    pub recommended: Option<String>,
    /// What each enabled simulated-area model suggests.
    pub sims: Vec<simulate::Suggestion>,
    /// The most recent thing worth telling the user.
    pub message: String,
}

fn stamp(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some((m.len(), t.as_secs()))
}

fn dir_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

pub struct Service {
    home: PathBuf,
    pub cfg: Config,
    plays: Vec<Play>,
    seen_ids: HashSet<String>,
    /// Replay files already handled, with the size and time they had.
    seen_files: HashMap<PathBuf, (u64, u64)>,
    /// Set when `seen_files` changed and must be written before the next tick ends.
    seen_dirty: bool,
    index: Option<SongIndex>,
    index_songs: Option<PathBuf>,
    index_mtime: Option<SystemTime>,
    /// Replays that are waiting for their beatmap to show up.
    nomap: HashSet<PathBuf>,
    /// Simulated 300 counts, one cache per model in `Model::ALL` order.
    sim_cache: [simulate::Cache; 2],
    status: Status,
    /// A replay file is left alone until it is this old, so a file the game
    /// is still writing is never read half-finished.
    pub min_age_secs: u64,
    /// Look at folders and processes, but write nothing and ingest nothing.
    pub read_only: bool,
    pub bt_cfg: backtest::Config,
    pub thresholds: Thresholds,
}

impl Service {
    pub fn new(home: &Path) -> Result<Service> {
        let cfg = Config::load(home)?;
        let plays = store::load(&home.join("data").join("plays.csv"))?;
        let seen_files = store::load_seen(&home.join("data").join("seen_replays.csv"))?;
        let mut svc = Service {
            home: home.to_path_buf(),
            cfg,
            seen_ids: plays.iter().map(|p| p.replay_id.clone()).collect(),
            plays,
            seen_files,
            seen_dirty: false,
            index: None,
            index_songs: None,
            index_mtime: None,
            nomap: HashSet::new(),
            sim_cache: Default::default(),
            status: Status::default(),
            min_age_secs: 2,
            read_only: false,
            bt_cfg: backtest::Config::default(),
            thresholds: Thresholds::default(),
        };
        if !svc.plays.is_empty() {
            let ev = pipeline::evaluate(&svc.plays, &svc.bt_cfg, &svc.thresholds);
            svc.set_summary(&ev);
        }
        Ok(svc)
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn archive_dir(&self) -> PathBuf {
        self.home.join("replays")
    }

    pub fn reports_dir(&self) -> PathBuf {
        self.home.join("reports")
    }

    /// The OpenTabletDriver settings file: the configured one, or the default location.
    pub fn otd_settings(&self) -> Option<PathBuf> {
        self.cfg.otd_settings.clone().or_else(otd::default_settings_path)
    }

    /// Re-run the backtest and both gates, and write the report and decision.
    /// Hosts call this once at startup; `Service::new` and `status` never write.
    pub fn decide(&mut self) -> Result<()> {
        if self.plays.is_empty() {
            return Ok(());
        }
        let ev = pipeline::evaluate(&self.plays, &self.bt_cfg, &self.thresholds);
        pipeline::write_report(&ev, &self.home.join("data"), &self.reports_dir())?;
        pipeline::write_decision(&ev, &self.bt_cfg, &self.thresholds, &self.home.join("decisions"))?;
        self.set_summary(&ev);
        let rows: Vec<(usize, usize)> = ev.bt.preds.iter().map(|p| (p.idx, p.session)).collect();
        self.run_sims(&rows);
        Ok(())
    }

    /// Re-judge the saved replays at other areas and update the suggestions.
    /// shortcut: every start re-simulates all saved replays (nothing is kept on
    /// disk), upgrade by persisting `sim_cache` if startup gets slow.
    fn run_sims(&mut self, rows: &[(usize, usize)]) {
        self.status.sims.clear();
        let models: Vec<Model> = Model::ALL.into_iter().filter(|&m| self.sim_settings(m).enabled).collect();
        let latest = self.plays.iter().max_by_key(|p| p.timestamp).map(|p| (p.area_w_mm, p.area_h_mm));
        let (Some(cur), false) = (self.status.area.or(latest), models.is_empty()) else { return };

        let songs = self
            .cfg
            .songs_dir
            .clone()
            .or_else(|| self.cfg.osu_dir.as_deref().map(OsuDirs::from_root).and_then(|d| d.songs))
            .filter(|s| s.is_dir());
        if let Some(songs) = songs {
            if self.index.is_none() || self.index_songs.as_deref() != Some(&songs) {
                if let Err(e) = self.build_index(&songs) {
                    self.status.message = format!("Cannot index beatmaps for the area simulation: {e:#}");
                }
            }
        }
        // Archived replays are named `<date>_<time>_<first 8 of the replay id>.osr`.
        let archive: HashMap<String, PathBuf> = beatmap::find_files(&self.archive_dir(), "osr")
            .into_iter()
            .filter_map(|f| {
                let id = f.file_stem()?.to_str()?.rsplit('_').next()?.to_string();
                Some((id, f))
            })
            .collect();
        let index = self.index.as_ref();
        let mut load = |p: &Play| {
            let path = archive.get(&p.replay_id[..8.min(p.replay_id.len())])?;
            let rp = crate::replay::parse(&std::fs::read(path).ok()?).ok()?;
            let map = index?.map.get(&p.beatmap_md5.to_ascii_lowercase())?;
            let bm = beatmap::parse(&String::from_utf8_lossy(&std::fs::read(map).ok()?)).ok()?;
            Some((bm, rp))
        };
        let mut caches = std::mem::take(&mut self.sim_cache);
        let mut out = Vec::new();
        for m in models {
            let i = Model::ALL.iter().position(|&x| x == m).unwrap_or(0);
            let st = self.sim_settings(m).clone();
            out.push(simulate::suggest(m, &st, &self.plays, rows, cur, self.cfg.jump_thresh, &mut caches[i], &mut load));
        }
        self.sim_cache = caches;
        self.status.sims = out;
    }

    fn sim_settings(&self, m: Model) -> &crate::config::SimSettings {
        match m {
            Model::Jitter => &self.cfg.sim_jitter,
            Model::Rescale => &self.cfg.sim_rescale,
        }
    }

    /// Apply the area a simulated-area model currently suggests.
    pub fn apply_sim(&mut self, m: Model, probe: &Probe) -> Result<String> {
        let rec = self
            .status
            .sims
            .iter()
            .find(|s| s.label == m.label())
            .and_then(|s| s.recommended.clone())
            .with_context(|| format!("{} has no area to suggest", m.label()))?;
        self.apply_area(&rec, probe)
    }

    fn set_summary(&mut self, ev: &pipeline::Evaluation) {
        self.status.decision = ev.summary();
        self.status.recommended = ev.area.recommended.clone();
    }

    pub fn set_auto_apply(&mut self, on: bool) -> Result<()> {
        self.cfg.auto_apply = on;
        self.cfg.save(&self.home)
    }

    /// Change the tablet driver's area to `WIDTHxHEIGHT` (mm).
    pub fn apply_area(&mut self, area: &str, probe: &Probe) -> Result<String> {
        let (w, h) = store::parse_area(area)?;
        let settings = self.otd_settings().context("cannot find the OpenTabletDriver settings folder")?;
        anyhow::ensure!(settings.exists(), "OpenTabletDriver settings not found at {}", settings.display());
        otd::write_area(&settings, w, h)?;
        let key = store::area_key(w, h);
        let msg = match probe.otd_daemon.as_deref().and_then(otd::console_path) {
            Some(console) => match otd::reload(&console, &settings) {
                Ok(()) => format!("Tablet area set to {key} mm"),
                Err(e) => format!("Tablet area {key} mm saved, but the driver did not load it ({e:#}). Restart OpenTabletDriver."),
            },
            None => format!("Tablet area {key} mm saved. Restart OpenTabletDriver to use it."),
        };
        self.status.message = msg.clone();
        Ok(msg)
    }

    /// Apply the area the gate currently recommends.
    pub fn apply_recommended(&mut self, probe: &Probe) -> Result<String> {
        let rec = self.status.recommended.clone().context("no area change is recommended")?;
        self.apply_area(&rec, probe)
    }

    fn save_seen(&self) -> Result<()> {
        store::save_seen(&self.home.join("data").join("seen_replays.csv"), &self.seen_files)
    }

    fn archive(&mut self, src: &Path, id: &str, mtime: u64) {
        let dir = self.archive_dir();
        if src.starts_with(&dir) {
            return;
        }
        let (y, mo, d, h, mi, s) = util::civil(mtime as i64);
        let name = format!("{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}{s:02}_{}.osr", &id[..8.min(id.len())]);
        let dst = dir.join(name);
        if !dst.exists() && std::fs::create_dir_all(&dir).is_ok() && std::fs::copy(src, &dst).is_ok() {
            self.status.saved_replays += 1;
        }
    }

    /// Handle one replay file. Returns true if a play was added.
    fn handle(&mut self, path: &Path, area: (f64, f64)) -> bool {
        let Some(st) = stamp(path) else { return false };
        let Ok(bytes) = std::fs::read(path) else { return false };
        let Some(index) = self.index.as_ref() else { return false };
        let outcome = ingest::ingest_bytes(&bytes, index, area, self.cfg.jump_thresh, &self.seen_ids);
        self.seen_dirty = true;
        if !matches!(outcome, Outcome::Bad(_)) {
            self.archive(path, &ingest::replay_id(&bytes), st.1);
        }
        match outcome {
            Outcome::NoMap => {
                self.nomap.insert(path.to_path_buf());
                false
            }
            other => {
                self.nomap.remove(path);
                self.seen_files.insert(path.to_path_buf(), st);
                if let Outcome::Added(play) = other {
                    self.seen_ids.insert(play.replay_id.clone());
                    self.plays.push(*play);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn build_index(&mut self, songs: &Path) -> Result<()> {
        let cache = self.home.join("data").join("beatmap_index.csv");
        self.index_mtime = dir_mtime(songs);
        self.index = Some(beatmap::index_songs(songs, Some(&cache))?);
        self.index_songs = Some(songs.to_path_buf());
        Ok(())
    }

    /// One pass. Never panics on a missing folder; problems end up in `message`.
    pub fn tick(&mut self, probe: &Probe) -> Result<Status> {
        let dirs = self.detect_osu(probe)?;
        self.status.otd_running = probe.otd_daemon.is_some();
        let driver_area = self.read_driver_area();
        let (area, source) = self.resolve_area(driver_area);
        self.status.area = area;
        self.status.area_source = source;

        if !self.read_only {
            self.ingest_new(dirs.as_ref(), area)?;
        }
        self.status.waiting_for_map = self.nomap.len();
        self.status.plays = self.plays.len();
        if !self.read_only {
            self.auto_apply(probe, driver_area);
        }
        Ok(self.status.clone())
    }

    /// Finds osu!, remembers its folder, and returns the folders it uses.
    fn detect_osu(&mut self, probe: &Probe) -> Result<Option<OsuDirs>> {
        self.status.osu_running = probe.osu_exe.is_some();
        if let Some(root) = probe.osu_exe.as_deref().and_then(Path::parent) {
            if self.cfg.osu_dir.as_deref() != Some(root) {
                self.cfg.osu_dir = Some(root.to_path_buf());
                if !self.read_only {
                    self.cfg.save(&self.home)?;
                }
                self.status.message = format!("Found osu! at {}", root.display());
            }
        }
        let dirs = self.cfg.osu_dir.as_deref().map(OsuDirs::from_root);
        self.status.osu_dir = self.cfg.osu_dir.clone();
        self.status.lazer = dirs.as_ref().is_some_and(|d| d.lazer);
        Ok(dirs)
    }

    fn read_driver_area(&mut self) -> Option<TabletArea> {
        match self.otd_settings().map(|p| otd::read_area(&p)) {
            Some(Ok(a)) => a,
            Some(Err(e)) => {
                self.status.message = format!("Cannot read the tablet settings: {e:#}");
                None
            }
            None => None,
        }
    }

    /// The area new plays are logged with, and where that value came from.
    fn resolve_area(&self, driver: Option<TabletArea>) -> (Option<(f64, f64)>, &'static str) {
        if let Some(a) = driver {
            (Some((a.width, a.height)), "tablet driver")
        } else if let Some(p) = self.plays.iter().max_by_key(|p| p.timestamp) {
            (Some((p.area_w_mm, p.area_h_mm)), "last play")
        } else if let Some(a) = self.cfg.area() {
            (Some(a), "config")
        } else {
            (None, "")
        }
    }

    /// Replays in the osu! and configured folders that are new and old enough to read.
    fn scan_fresh(&self, replay_dirs: &[PathBuf]) -> Vec<PathBuf> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut fresh = Vec::new();
        for dir in replay_dirs {
            for f in beatmap::find_files(dir, "osr") {
                let Some(st) = stamp(&f) else { continue };
                if self.seen_files.get(&f) == Some(&st) || self.nomap.contains(&f) {
                    continue;
                }
                if now.saturating_sub(st.1) < self.min_age_secs {
                    continue;
                }
                fresh.push(f);
            }
        }
        fresh
    }

    /// Ingest new replays, log the plays, and save the state they change.
    fn ingest_new(&mut self, dirs: Option<&OsuDirs>, area: Option<(f64, f64)>) -> Result<()> {
        let mut replay_dirs = dirs.map(|d| d.replay_dirs.clone()).unwrap_or_default();
        replay_dirs.extend(self.cfg.replay_dirs.iter().cloned());
        let songs = self.cfg.songs_dir.clone().or_else(|| dirs.and_then(|d| d.songs.clone()));
        let fresh = self.scan_fresh(&replay_dirs);
        if fresh.is_empty() && self.nomap.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(self.home.join("data"))?;

        let mut added = 0;
        match (area, songs.as_deref().filter(|s| s.is_dir())) {
            (None, _) => {
                self.status.message =
                    "Tablet area unknown: open OpenTabletDriver, or set area_w_mm and area_h_mm in config.json".into();
            }
            (_, None) => {
                self.status.message = if self.status.lazer {
                    "osu!lazer keeps maps in its own store: set songs_dir in config.json to a folder of .osu files".into()
                } else {
                    "Songs folder not found: set songs_dir in config.json".into()
                };
            }
            (Some(area), Some(songs)) => {
                if self.index.is_none() || self.index_songs.as_deref() != Some(songs) {
                    self.build_index(songs)?;
                }
                for f in &fresh {
                    added += self.handle(f, area) as usize;
                }
                // A replay for a map that was not in Songs yet: look again
                // once the Songs folder has changed.
                if !self.nomap.is_empty() && dir_mtime(songs) != self.index_mtime {
                    self.build_index(songs)?;
                    for f in self.nomap.clone() {
                        added += self.handle(&f, area) as usize;
                    }
                }
            }
        }

        // Plays before seen-files: if the process dies between the two writes,
        // a replay is re-read and found as a duplicate, never lost.
        if added > 0 {
            self.plays.sort_by_key(|p| p.timestamp);
            store::save(&self.home.join("data").join("plays.csv"), &self.plays)?;
            self.decide()?;
            self.status.message = format!("{added} new play(s) analysed");
        }
        if self.seen_dirty {
            self.save_seen()?;
            self.seen_dirty = false;
        }
        Ok(())
    }

    /// Apply a recommended area, but never in the middle of a session.
    fn auto_apply(&mut self, probe: &Probe, driver: Option<TabletArea>) {
        if !self.cfg.auto_apply || self.status.osu_running {
            return;
        }
        if let (Some(rec), Some(a)) = (self.status.recommended.clone(), driver) {
            if store::area_key(a.width, a.height) != rec {
                if let Err(e) = self.apply_area(&rec, probe) {
                    self.status.message = format!("Could not change the tablet area: {e:#}");
                }
            }
        }
    }
}

/// How long the host should wait before the next tick.
pub fn poll_interval(status: &Status) -> std::time::Duration {
    std::time::Duration::from_secs(if status.osu_running { 3 } else { 15 })
}

/// A few lines describing the current state, for the console and the tray.
pub fn describe(s: &Status) -> String {
    let mut out = String::new();
    out.push_str(&match (&s.osu_dir, s.osu_running) {
        (_, true) => "osu!: running\n".to_string(),
        (Some(_), false) => "osu!: not running\n".to_string(),
        (None, false) => "osu!: not found yet (start osu! once)\n".to_string(),
    });
    out.push_str(&match s.area {
        Some((w, h)) => format!("Tablet area: {} mm (from {})\n", store::area_key(w, h), s.area_source),
        None => "Tablet area: unknown\n".to_string(),
    });
    out.push_str(&format!("OpenTabletDriver: {}\n", running_text(s.otd_running)));
    out.push_str(&format!("Plays logged: {}", s.plays));
    if s.waiting_for_map > 0 {
        out.push_str(&format!(" ({} waiting for their beatmap)", s.waiting_for_map));
    }
    out.push('\n');
    if let Some(r) = &s.recommended {
        out.push_str(&format!("Recommended area: {r} mm\n"));
    }
    for sim in &s.sims {
        out.push_str(&format!("{}: {}\n", sim.label, sim.detail));
    }
    if !s.message.is_empty() {
        out.push_str(&format!("{}\n", s.message));
    }
    out
}

/// "running" or "not running", for console and tray text.
pub fn running_text(running: bool) -> &'static str {
    if running {
        "running"
    } else {
        "not running"
    }
}
