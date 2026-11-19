use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand};
use osu_area::ingest::Outcome;
use osu_area::service::{self, Service, SystemProbe};
use osu_area::{backtest, beatmap, config, gate, ingest, otd, pipeline, startup, store};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "osu-area", version, about = "Track osu! circle-aim accuracy, backtest its prediction and gate tablet-area changes")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read new replays and add them to the play log
    Ingest(IngestArgs),
    /// Backtest both predictors on every past play and write a report
    Backtest(RunArgs),
    /// Backtest, then decide which predictor to trust and whether the tablet area changes
    Decide(RunArgs),
    /// Run the background service in this window (the tray app runs the same thing hidden)
    Service,
    /// Show what the background service sees right now
    Status,
    /// Start the tray app when you sign in to Windows
    Startup {
        #[arg(value_parser = ["on", "off", "status"])]
        action: String,
    },
    /// Show the tablet driver's area, or change it with --set
    Tablet {
        /// New area, WIDTHxHEIGHT in mm
        #[arg(long)]
        set: Option<String>,
    },
}

#[derive(Args)]
struct IngestArgs {
    /// A .osr file or a folder of them (searched recursively)
    #[arg(long)]
    replays: PathBuf,
    /// The osu! Songs folder (any folder containing the .osu files)
    #[arg(long)]
    songs: PathBuf,
    /// Tablet area used for these plays, WIDTHxHEIGHT in mm (e.g. 100x62.5).
    /// Required the first time; afterwards defaults to the last logged area.
    #[arg(long)]
    area: Option<String>,
    /// Folder holding plays.csv and the beatmap hash cache
    #[arg(long, default_value = "data")]
    data: PathBuf,
    /// A circle counts as circle-aim if it is at least this many radii from the previous circle
    #[arg(long, default_value_t = 2.0)]
    jump_thresh: f64,
}

#[derive(Args)]
struct RunArgs {
    #[arg(long, default_value = "data")]
    data: PathBuf,
    #[arg(long, default_value = "reports")]
    reports: PathBuf,
    #[arg(long, default_value = "decisions")]
    decisions: PathBuf,
    /// Minutes without a play before a new session starts
    #[arg(long, default_value_t = backtest::Config::default().session_gap_min)]
    session_gap_min: f64,
    /// Ignore plays with fewer circle-aim objects than this
    #[arg(long, default_value_t = backtest::Config::default().min_aim)]
    min_aim: usize,
    /// Plays scored by both predictors before the candidate can win
    #[arg(long, default_value_t = gate::Thresholds::default().min_paired_plays)]
    min_plays: usize,
    /// Required error improvement of the candidate, percentage points
    #[arg(long, default_value_t = gate::Thresholds::default().min_improve_pp)]
    min_improve: f64,
    /// Plays needed on a tablet area before it can be compared
    #[arg(long, default_value_t = gate::Thresholds::default().min_plays_per_area)]
    min_plays_per_area: usize,
    /// Required predicted gain of a new area, percentage points
    #[arg(long, default_value_t = gate::Thresholds::default().min_area_gain_pp)]
    min_area_gain: f64,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Ingest(a) => ingest_cmd(a),
        Cmd::Backtest(a) => run(a, false),
        Cmd::Decide(a) => run(a, true),
        Cmd::Service => service_cmd(),
        Cmd::Status => status_cmd(),
        Cmd::Startup { action } => startup_cmd(&action),
        Cmd::Tablet { set } => tablet_cmd(set),
    }
}

fn ingest_cmd(a: IngestArgs) -> Result<()> {
    std::fs::create_dir_all(&a.data)?;
    let plays_path = a.data.join("plays.csv");
    let mut plays = store::load(&plays_path)?;
    let area = match &a.area {
        Some(s) => store::parse_area(s)?,
        None => plays
            .iter()
            .max_by_key(|p| p.timestamp)
            .map(|p| (p.area_w_mm, p.area_h_mm))
            .ok_or_else(|| anyhow!("no area logged yet: pass --area WIDTHxHEIGHT (mm) for the first ingest"))?,
    };

    let files = beatmap::find_files(&a.replays, "osr");
    anyhow::ensure!(!files.is_empty(), "no .osr files found in {}", a.replays.display());
    let index = beatmap::index_songs(&a.songs, Some(&a.data.join("beatmap_index.csv")))?;
    println!("{} replay file(s), {} beatmap(s) indexed", files.len(), index.map.len());

    let mut seen: HashSet<String> = plays.iter().map(|p| p.replay_id.clone()).collect();
    let mut counts = ingest::Counts::default();
    for f in &files {
        let Ok(bytes) = std::fs::read(f) else {
            counts.bad += 1;
            continue;
        };
        let outcome = ingest::ingest_bytes(&bytes, &index, area, a.jump_thresh, &seen);
        if let Outcome::Bad(e) = &outcome {
            eprintln!("skipping {}: {e}", f.display());
        }
        if let Some(p) = counts.record(outcome) {
            seen.insert(p.replay_id.clone());
            plays.push(*p);
        }
    }
    plays.sort_by_key(|p| p.timestamp);
    store::save(&plays_path, &plays)?;
    println!(
        "added {} (area {} mm), already ingested {}, beatmap not found {}, other mode or auto/relax {}, unreadable {}",
        counts.added,
        store::area_key(area.0, area.1),
        counts.duplicate,
        counts.no_map,
        counts.skipped,
        counts.bad
    );
    println!("{} plays in {}", plays.len(), plays_path.display());
    Ok(())
}

fn run(a: RunArgs, decide: bool) -> Result<()> {
    let plays = store::load(&a.data.join("plays.csv"))?;
    anyhow::ensure!(!plays.is_empty(), "no plays in {}: run `osu-area ingest` first", a.data.display());
    let cfg = backtest::Config {
        session_gap_min: a.session_gap_min,
        min_aim: a.min_aim,
        ..Default::default()
    };
    let th = gate::Thresholds {
        min_paired_plays: a.min_plays,
        min_improve_pp: a.min_improve,
        min_plays_per_area: a.min_plays_per_area,
        min_area_gain_pp: a.min_area_gain,
        ..Default::default()
    };

    let ev = pipeline::evaluate(&plays, &cfg, &th);
    let rpath = pipeline::write_report(&ev, &a.data, &a.reports)?;
    if decide {
        print!("{}", ev.summary());
        let dpath = pipeline::write_decision(&ev, &cfg, &th, &a.decisions)?;
        println!("decision: {}", dpath.display());
    } else {
        println!(
            "{} plays in {} sessions; {} scored by both predictors",
            ev.cmp.n_plays, ev.cmp.n_sessions, ev.cmp.n_paired
        );
        if let (Some(b), Some(c)) = (ev.cmp.mae_b0_pp, ev.cmp.mae_c1_pp) {
            println!("mean absolute error per map: baseline {b:.2} pp, candidate {c:.2} pp");
        }
    }
    println!("report: {}", rpath.display());
    Ok(())
}

fn service_cmd() -> Result<()> {
    let home = config::home_dir();
    let mut svc = Service::new(&home)?;
    svc.decide()?;
    let mut probe = SystemProbe::new();
    println!("osu-area service running. Files are in {}. Press Ctrl+C to stop.", home.display());
    let mut last = None;
    loop {
        let status = svc.tick(&probe.probe())?;
        if last.as_ref() != Some(&status) {
            println!("\n{}", service::describe(&status));
            if !status.decision.is_empty() && last.as_ref().map(|l: &service::Status| &l.decision) != Some(&status.decision) {
                println!("{}", status.decision);
            }
        }
        let wait = service::poll_interval(&status);
        last = Some(status);
        std::thread::sleep(wait);
    }
}

fn status_cmd() -> Result<()> {
    let home = config::home_dir();
    let mut svc = Service::new(&home)?;
    // Look, but do not ingest or write: a half-written replay must stay untouched.
    svc.read_only = true;
    let status = svc.tick(&SystemProbe::new().probe())?;
    println!("Files: {}", home.display());
    print!("{}", service::describe(&status));
    println!("Start at sign-in: {}", if startup::is_enabled() { "on" } else { "off" });
    println!("Apply area changes automatically: {}", if svc.cfg.auto_apply { "on" } else { "off" });
    if !status.decision.is_empty() {
        println!("\n{}", status.decision);
    }
    Ok(())
}

fn startup_cmd(action: &str) -> Result<()> {
    match action {
        "on" => startup::set_enabled(true)?,
        "off" => startup::set_enabled(false)?,
        _ => {}
    }
    println!("Start at sign-in: {}", if startup::is_enabled() { "on" } else { "off" });
    Ok(())
}

fn tablet_cmd(set: Option<String>) -> Result<()> {
    let home = config::home_dir();
    let mut svc = Service::new(&home)?;
    let probe = SystemProbe::new().probe();
    if let Some(area) = set {
        println!("{}", svc.apply_area(&area, &probe)?);
    }
    let path = svc.otd_settings();
    match path.as_deref().map(otd::read_area) {
        Some(Ok(Some(a))) => println!(
            "Tablet area: {} mm, centred at {:.2}, {:.2}",
            store::area_key(a.width, a.height),
            a.x,
            a.y
        ),
        Some(Ok(None)) => println!("No tablet area found in {}", path.unwrap().display()),
        Some(Err(e)) => println!("Cannot read the tablet settings: {e:#}"),
        None => println!("Cannot find the OpenTabletDriver settings folder"),
    }
    println!("OpenTabletDriver: {}", service::running_text(probe.otd_daemon.is_some()));
    Ok(())
}
