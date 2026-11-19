//! Runs the real binary on files on disk: ingest -> backtest -> decide.

use osu_area::replay::{self, Frame, Replay};
use osu_area::{beatmap, store};
use std::path::Path;
use std::process::Command;

fn map_text() -> String {
    let mut s = String::from(
        "osu file format v14\n\n[General]\nMode: 0\n\n[Metadata]\nTitle:Jumps, with a comma\nArtist:Nobody\nVersion:Hard\n\n[Difficulty]\nCircleSize:4\nOverallDifficulty:8\nApproachRate:9\n\n[TimingPoints]\n0,300,4,2,0,50,1,0\n\n[HitObjects]\n",
    );
    for i in 0..16 {
        let x = if i % 2 == 0 { 100 } else { 400 };
        s.push_str(&format!("{x},192,{},1,0,0:0:0:0:\n", 1000 + i * 300));
    }
    s
}

/// Presses every circle; the first `late` aim circles are hit 50 ms late (a 100).
fn replay_bytes(md5: &str, timestamp: i64, late: usize, mode: u8) -> Vec<u8> {
    let mut frames = vec![Frame { time: 0, x: 256.0, y: 192.0, keys: 0 }];
    for i in 0..16i64 {
        let x = if i % 2 == 0 { 100.0 } else { 400.0 };
        let t = 1000 + i * 300 + if i >= 1 && (i as usize) <= late { 50 } else { 0 };
        frames.push(Frame { time: t, x, y: 192.0, keys: 5 });
        frames.push(Frame { time: t + 20, x, y: 192.0, keys: 0 });
    }
    frames.push(Frame { time: 6000, x: 256.0, y: 192.0, keys: 0 });
    replay::encode(&Replay {
        mode,
        version: 20_230_101,
        beatmap_md5: md5.into(),
        player: "tester".into(),
        timestamp,
        frames,
        ..Default::default()
    })
    .unwrap()
}

fn osu_area(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_osu-area")).current_dir(dir).args(args).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "osu-area {args:?} failed:\n{text}");
    text
}

#[test]
fn ingest_backtest_decide() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli_e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("songs/set")).unwrap();
    std::fs::create_dir_all(dir.join("replays")).unwrap();
    let map = map_text();
    std::fs::write(dir.join("songs/set/map.osu"), &map).unwrap();
    let md5 = beatmap::md5_hex(map.as_bytes());

    // 3 sessions a day apart, 2 plays each, with 0..5 late hits.
    for s in 0..3i64 {
        for k in 0..2i64 {
            let n = (s * 2 + k) as usize;
            let bytes = replay_bytes(&md5, 1_700_000_000 + s * 86_400 + k * 300, n, 0);
            std::fs::write(dir.join(format!("replays/play{n}.osr")), bytes).unwrap();
        }
    }
    // Things that must be skipped, not ingested.
    std::fs::write(dir.join("replays/taiko.osr"), replay_bytes(&md5, 1_700_300_000, 0, 1)).unwrap();
    std::fs::write(dir.join("replays/unknown_map.osr"), replay_bytes("00000000000000000000000000000000", 1_700_300_000, 0, 0)).unwrap();
    std::fs::write(dir.join("replays/garbage.osr"), b"not a replay").unwrap();

    // The first ingest must be told the area.
    let no_area = Command::new(env!("CARGO_BIN_EXE_osu-area"))
        .current_dir(&dir)
        .args(["ingest", "--replays", "replays", "--songs", "songs"])
        .output()
        .unwrap();
    assert!(!no_area.status.success());

    let out = osu_area(&dir, &["ingest", "--replays", "replays", "--songs", "songs", "--area", "100x62.5"]);
    assert!(out.contains("added 6 (area 100.00x62.50 mm)"), "{out}");
    assert!(out.contains("beatmap not found 1"), "{out}");
    assert!(out.contains("other mode or auto/relax 1"), "{out}");
    assert!(out.contains("unreadable 1"), "{out}");

    let plays = store::load(&dir.join("data/plays.csv")).unwrap();
    assert_eq!(plays.len(), 6);
    assert_eq!(plays[0].title, "Nobody - Jumps, with a comma");
    for (n, p) in plays.iter().enumerate() {
        assert_eq!(p.n_aim, 15);
        assert_eq!(p.n300_aim, 15 - n, "play {n}");
        assert_eq!(p.n_miss_aim, 0);
        assert_eq!((p.area_w_mm, p.area_h_mm), (100.0, 62.5));
    }

    // Ingesting again adds nothing and reuses the logged area.
    let again = osu_area(&dir, &["ingest", "--replays", "replays", "--songs", "songs"]);
    assert!(again.contains("added 0") && again.contains("already ingested 6"), "{again}");

    osu_area(&dir, &["backtest"]);
    let sessions = std::fs::read_to_string(dir.join("data/sessions.csv")).unwrap();
    assert_eq!(sessions.lines().count(), 4, "{sessions}"); // header + 3 sessions

    let out = osu_area(&dir, &["decide"]);
    assert!(out.contains("Predictor: keep the baseline (B0)"), "{out}");
    assert!(out.contains("Tablet area: keep 100.00x62.50 mm"), "{out}");
    // Last session: plays 4 and 5 -> (11 + 10) / 30 = 70%.
    assert!(out.contains("actual 300 rate 70.00%"), "{out}");

    let decision = std::fs::read_dir(dir.join("decisions")).unwrap().next().unwrap().unwrap().path();
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(decision).unwrap()).unwrap();
    assert_eq!(json["predictor"]["active"], "B0");
    assert_eq!(json["area"]["current"], "100.00x62.50");
    assert!(json["area"]["recommended"].is_null());
    assert_eq!(std::fs::read_dir(dir.join("reports")).unwrap().count(), 1);
}

#[test]
fn status_and_tablet_write_nothing() {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli_status_home");
    let _ = std::fs::remove_dir_all(&home);
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_osu-area"))
            .env("OSU_AREA_HOME", &home)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "osu-area {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };

    // Fresh home: nothing exists before, nothing is created by either command.
    run(&["status"]);
    run(&["tablet"]);
    assert!(!home.exists(), "status/tablet created {}", home.display());

    // With a play log present, startup evaluation runs in memory only.
    std::fs::create_dir_all(home.join("data")).unwrap();
    store::save(&home.join("data/plays.csv"), &[store::Play { area_w_mm: 100.0, area_h_mm: 62.5, ..Default::default() }]).unwrap();
    run(&["status"]);
    run(&["tablet"]);
    assert!(!home.join("reports").exists());
    assert!(!home.join("decisions").exists());
    assert!(!home.join("data/sessions.csv").exists());
}
