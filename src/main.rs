use anyhow::{anyhow, Context, Result};
use clap::{Args, Parser, Subcommand};
use osu_area::{analyze, backtest, beatmap, gate, predict, replay, report, store, util};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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
    #[arg(long, default_value_t = 60.0)]
    session_gap_min: f64,
    /// Ignore plays with fewer circle-aim objects than this
    #[arg(long, default_value_t = 10)]
    min_aim: usize,
    /// Plays scored by both predictors before the candidate can win
    #[arg(long, default_value_t = 30)]
    min_plays: usize,
    /// Required error improvement of the candidate, percentage points
    #[arg(long, default_value_t = 1.0)]
    min_improve: f64,
    /// Plays needed on a tablet area before it can be compared
    #[arg(long, default_value_t = 10)]
    min_plays_per_area: usize,
    /// Required predicted gain of a new area, percentage points
    #[arg(long, default_value_t = 1.0)]
    min_area_gain: f64,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Ingest(a) => ingest(a),
        Cmd::Backtest(a) => run(a, false),
        Cmd::Decide(a) => run(a, true),
    }
}

fn ingest(a: IngestArgs) -> Result<()> {
    std::fs::create_dir_all(&a.data)?;
    let plays_path = a.data.join("plays.csv");
    let mut plays = store::load(&plays_path)?;
    let (area_w, area_h) = match &a.area {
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
    let (mut added, mut dup, mut no_map, mut skipped, mut bad) = (0, 0, 0, 0, 0);
    for f in &files {
        let Ok(bytes) = std::fs::read(f) else {
            bad += 1;
            continue;
        };
        let id = beatmap::md5_hex(&bytes);
        if seen.contains(&id) {
            dup += 1;
            continue;
        }
        let rp = match replay::parse(&bytes) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("skipping {}: {e:#}", f.display());
                bad += 1;
                continue;
            }
        };
        if rp.mode != 0 || rp.mods & analyze::MODS_NOT_PLAYED != 0 {
            skipped += 1;
            continue;
        }
        let Some(map_path) = index.map.get(&rp.beatmap_md5.to_ascii_lowercase()) else {
            no_map += 1;
            continue;
        };
        let text = std::fs::read(map_path).with_context(|| format!("reading {}", map_path.display()))?;
        let bm = beatmap::parse(&String::from_utf8_lossy(&text))?;
        if bm.mode != 0 {
            skipped += 1;
            continue;
        }
        let Some(m) = analyze::analyze(&bm, &rp, a.jump_thresh) else {
            bad += 1;
            continue;
        };
        seen.insert(id.clone());
        plays.push(store::Play {
            replay_id: id,
            beatmap_md5: rp.beatmap_md5.clone(),
            timestamp: rp.timestamp,
            time_utc: util::iso(rp.timestamp),
            player: rp.player.clone(),
            title: format!("{} - {}", bm.artist, bm.title),
            version: bm.version.clone(),
            mods: rp.mods,
            lazer: rp.is_lazer(),
            area_w_mm: area_w,
            area_h_mm: area_h,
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
        });
        added += 1;
    }
    plays.sort_by_key(|p| p.timestamp);
    store::save(&plays_path, &plays)?;
    println!(
        "added {added} (area {} mm), already ingested {dup}, beatmap not found {no_map}, other mode or auto/relax {skipped}, unreadable {bad}",
        store::area_key(area_w, area_h)
    );
    println!("{} plays in {}", plays.len(), plays_path.display());
    Ok(())
}

fn write(dir: &Path, name: &str, body: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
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

    let bt = backtest::run(&plays, &cfg);
    let cmp = backtest::compare(&bt, &cfg);
    let pd = gate::predictor_gate(&cmp, &th);
    let ad = gate::area_gate(&plays, &bt, &cfg, &th, pd.pass);
    let hist: Vec<f64> = bt.preds.iter().map(|p| p.actual).collect();
    let next = predict::ewma(&hist, cfg.alpha);

    let mut w = csv::Writer::from_path(a.data.join("sessions.csv"))?;
    for s in &bt.sessions {
        w.serialize(s)?;
    }
    w.flush()?;

    let date = util::date(util::now_unix());
    let md = report::markdown(&date, &bt, &cmp, &pd, &ad, next);
    let rpath = write(&a.reports, &format!("backtest_{date}.md"), &md)?;

    if decide {
        print!("{}", report::summary(&bt, &pd, &ad, next));
        let rec = report::DecisionRecord {
            date: date.clone(),
            config: &cfg,
            thresholds: &th,
            comparison: &cmp,
            predictor: &pd,
            area: &ad,
            next_session_baseline: next,
        };
        let dpath = write(&a.decisions, &format!("decision_{date}.json"), &serde_json::to_string_pretty(&rec)?)?;
        println!("decision: {}", dpath.display());
    } else {
        println!(
            "{} plays in {} sessions; {} scored by both predictors",
            cmp.n_plays, cmp.n_sessions, cmp.n_paired
        );
        if let (Some(b), Some(c)) = (cmp.mae_b0_pp, cmp.mae_c1_pp) {
            println!("mean absolute error per map: baseline {b:.2} pp, candidate {c:.2} pp");
        }
    }
    println!("report: {}", rpath.display());
    Ok(())
}
