//! The background service against a fake osu! install and tablet settings file.

use osu_area::config::Config;
use osu_area::replay::{self, Frame, Replay};
use osu_area::service::{Probe, Service};
use osu_area::{beatmap, otd};
use std::path::{Path, PathBuf};

fn map_text(title: &str) -> String {
    let mut s = format!(
        "osu file format v14\n\n[General]\nMode: 0\n\n[Metadata]\nTitle:{title}\nArtist:Nobody\nVersion:Hard\n\n[Difficulty]\nCircleSize:4\nOverallDifficulty:8\nApproachRate:9\n\n[TimingPoints]\n0,300,4,2,0,50,1,0\n\n[HitObjects]\n"
    );
    for i in 0..16 {
        let x = if i % 2 == 0 { 100 } else { 400 };
        s.push_str(&format!("{x},192,{},1,0,0:0:0:0:\n", 1000 + i * 300));
    }
    s
}

fn replay_bytes(md5: &str, timestamp: i64, mode: u8) -> Vec<u8> {
    let mut frames = vec![Frame { time: 0, x: 256.0, y: 192.0, keys: 0 }];
    for i in 0..16i64 {
        let x = if i % 2 == 0 { 100.0 } else { 400.0 };
        frames.push(Frame { time: 1000 + i * 300, x, y: 192.0, keys: 5 });
        frames.push(Frame { time: 1020 + i * 300, x, y: 192.0, keys: 0 });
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

const OTD: &str = r#"{"Profiles":[{"AbsoluteModeSettings":{"Tablet":{"Width":100.0,"Height":62.5,"X":76.0,"Y":47.5,"Rotation":0.0}}}]}"#;

struct Fixture {
    home: PathBuf,
    osu: PathBuf,
    otd: PathBuf,
    md5: String,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("service_{name}"));
        let _ = std::fs::remove_dir_all(&base);
        let (home, osu) = (base.join("home"), base.join("osu!"));
        std::fs::create_dir_all(osu.join("Songs/set")).unwrap();
        std::fs::create_dir_all(osu.join("Data/r")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let map = map_text("First");
        std::fs::write(osu.join("Songs/set/map.osu"), &map).unwrap();
        let otd = base.join("otd/settings.json");
        std::fs::create_dir_all(otd.parent().unwrap()).unwrap();
        // Point the service at the fake tablet settings instead of the real ones.
        Config { otd_settings: Some(otd.clone()), ..Default::default() }.save(&home).unwrap();
        Fixture { home, osu, otd, md5: beatmap::md5_hex(map.as_bytes()) }
    }

    fn service(&self) -> Service {
        let mut s = Service::new(&self.home).unwrap();
        s.min_age_secs = 0;
        s
    }

    fn running(&self) -> Probe {
        Probe { osu_exe: Some(self.osu.join("osu!.exe")), otd_daemon: None }
    }

    fn archived(&self) -> usize {
        std::fs::read_dir(self.home.join("replays")).map(|d| d.count()).unwrap_or(0)
    }
}

#[test]
fn finds_osu_saves_and_ingests_new_replays() {
    let fx = Fixture::new("basic");
    std::fs::write(&fx.otd, OTD).unwrap();
    let mut svc = fx.service();

    // Nothing running, nothing known yet.
    let s = svc.tick(&Probe::default()).unwrap();
    assert!(!s.osu_running && s.osu_dir.is_none());
    assert_eq!(s.area, Some((100.0, 62.5)));
    assert_eq!(s.area_source, "tablet driver");
    assert_eq!(s.plays, 0);

    // osu! starts and writes a replay for a local score.
    std::fs::write(fx.osu.join("Data/r/a.osr"), replay_bytes(&fx.md5, 1_700_000_000, 0)).unwrap();
    let s = svc.tick(&fx.running()).unwrap();
    assert!(s.osu_running);
    assert_eq!(s.osu_dir.as_deref(), Some(fx.osu.as_path()));
    assert_eq!(s.plays, 1);
    assert_eq!(s.saved_replays, 1);
    assert_eq!(fx.archived(), 1);
    assert!(s.decision.contains("Tablet area: keep 100.00x62.50 mm"), "{}", s.decision);
    assert_eq!(Config::load(&fx.home).unwrap().osu_dir, Some(fx.osu.clone()));
    // Both simulated-area models report, and wait for more plays.
    assert_eq!(s.sims.len(), 2);
    assert!(s.sims.iter().all(|m| m.recommended.is_none() && m.detail.contains("need 20")), "{:?}", s.sims);
    assert!(svc.apply_sim(osu_area::simulate::Model::Jitter, &Probe::default()).is_err());

    // A manual export of the same play, a taiko replay and a broken file.
    std::fs::create_dir_all(fx.osu.join("Replays")).unwrap();
    std::fs::copy(fx.osu.join("Data/r/a.osr"), fx.osu.join("Replays/export.osr")).unwrap();
    std::fs::write(fx.osu.join("Data/r/taiko.osr"), replay_bytes(&fx.md5, 1_700_000_100, 1)).unwrap();
    std::fs::write(fx.osu.join("Data/r/junk.osr"), b"nope").unwrap();
    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!(s.plays, 1);
    // The taiko replay is still saved; the duplicate and the junk add nothing.
    assert_eq!(fx.archived(), 2);

    // osu! closes: the folder is remembered and still watched.
    std::fs::write(fx.osu.join("Data/r/b.osr"), replay_bytes(&fx.md5, 1_700_000_300, 0)).unwrap();
    let s = svc.tick(&Probe::default()).unwrap();
    assert!(!s.osu_running);
    assert_eq!(s.plays, 2);

    // Restarting the service does not ingest or save anything twice.
    drop(svc);
    let mut svc = fx.service();
    let s = svc.tick(&Probe::default()).unwrap();
    assert_eq!(s.plays, 2);
    assert_eq!(s.saved_replays, 0);
    assert_eq!(fx.archived(), 3);
    assert!(fx.home.join("data/sessions.csv").exists());
    assert_eq!(std::fs::read_dir(fx.home.join("decisions")).unwrap().count(), 1);
}

#[test]
fn replay_waits_for_its_beatmap() {
    let fx = Fixture::new("nomap");
    std::fs::write(&fx.otd, OTD).unwrap();
    let mut svc = fx.service();
    let new_map = map_text("Downloaded later");
    let md5 = beatmap::md5_hex(new_map.as_bytes());
    std::fs::write(fx.osu.join("Data/r/later.osr"), replay_bytes(&md5, 1_700_000_000, 0)).unwrap();

    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!((s.plays, s.waiting_for_map), (0, 1));
    assert_eq!(fx.archived(), 1); // saved even though it cannot be analysed yet
    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!((s.plays, s.waiting_for_map), (0, 1));

    // The map shows up in Songs.
    std::fs::create_dir_all(fx.osu.join("Songs/new set")).unwrap();
    std::fs::write(fx.osu.join("Songs/new set/new.osu"), &new_map).unwrap();
    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!((s.plays, s.waiting_for_map), (1, 0));
    assert_eq!(fx.archived(), 1);
}

#[test]
fn nothing_is_ingested_until_the_area_is_known() {
    let fx = Fixture::new("noarea");
    let mut svc = fx.service();
    std::fs::write(fx.osu.join("Data/r/a.osr"), replay_bytes(&fx.md5, 1_700_000_000, 0)).unwrap();
    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!(s.plays, 0);
    assert_eq!(s.area, None);
    assert!(s.message.contains("Tablet area unknown"), "{}", s.message);

    // The tablet driver's settings appear: the waiting replay is picked up.
    std::fs::write(&fx.otd, OTD).unwrap();
    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!(s.plays, 1);

    // If the driver's file goes away, the last logged area is used.
    std::fs::remove_file(&fx.otd).unwrap();
    let s = svc.tick(&fx.running()).unwrap();
    assert_eq!((s.area, s.area_source), (Some((100.0, 62.5)), "last play"));
}

#[test]
fn a_file_still_being_written_is_left_alone() {
    let fx = Fixture::new("fresh");
    std::fs::write(&fx.otd, OTD).unwrap();
    let mut svc = fx.service();
    svc.min_age_secs = 3600;
    std::fs::write(fx.osu.join("Data/r/a.osr"), replay_bytes(&fx.md5, 1_700_000_000, 0)).unwrap();
    assert_eq!(svc.tick(&fx.running()).unwrap().plays, 0);
    svc.min_age_secs = 0;
    assert_eq!(svc.tick(&fx.running()).unwrap().plays, 1);
}

#[test]
fn applying_an_area_rewrites_the_tablet_settings() {
    let fx = Fixture::new("apply");
    std::fs::write(&fx.otd, OTD).unwrap();
    let mut svc = fx.service();
    svc.tick(&Probe::default()).unwrap();

    // No recommendation yet, so there is nothing to apply.
    assert!(svc.apply_recommended(&Probe::default()).is_err());
    assert_eq!(otd::read_area(&fx.otd).unwrap().unwrap().width, 100.0);

    let msg = svc.apply_area("80x50", &Probe::default()).unwrap();
    assert!(msg.contains("80.00x50.00") && msg.contains("Restart OpenTabletDriver"), "{msg}");
    let a = otd::read_area(&fx.otd).unwrap().unwrap();
    assert_eq!((a.width, a.height, a.x, a.y), (80.0, 50.0, 76.0, 47.5));
    assert_eq!(svc.tick(&Probe::default()).unwrap().area, Some((80.0, 50.0)));

    // The automatic setting is remembered.
    svc.set_auto_apply(true).unwrap();
    assert!(Config::load(&fx.home).unwrap().auto_apply);
}

#[test]
fn read_only_tick_writes_and_ingests_nothing() {
    let fx = Fixture::new("readonly");
    std::fs::write(&fx.otd, OTD).unwrap();
    std::fs::write(fx.osu.join("Data/r/a.osr"), replay_bytes(&fx.md5, 1_700_000_000, 0)).unwrap();
    let mut svc = fx.service();
    svc.read_only = true;

    let s = svc.tick(&fx.running()).unwrap();
    assert!(s.osu_running);
    assert_eq!((s.plays, s.saved_replays), (0, 0));
    assert_eq!(fx.archived(), 0);
    assert!(!fx.home.join("data/plays.csv").exists());
    assert!(!fx.home.join("data/seen_replays.csv").exists());
    assert!(Config::load(&fx.home).unwrap().osu_dir.is_none());

    // The same replay is picked up once the service is allowed to write.
    svc.read_only = false;
    assert_eq!(svc.tick(&fx.running()).unwrap().plays, 1);
    assert!(fx.home.join("data/seen_replays.csv").exists());
}

#[test]
fn starting_the_service_writes_no_reports() {
    let fx = Fixture::new("noreport");
    std::fs::write(&fx.otd, OTD).unwrap();
    std::fs::write(fx.osu.join("Data/r/a.osr"), replay_bytes(&fx.md5, 1_700_000_000, 0)).unwrap();
    fx.service().tick(&fx.running()).unwrap(); // writes the play log, report and decision
    std::fs::remove_dir_all(fx.home.join("reports")).unwrap();
    std::fs::remove_dir_all(fx.home.join("decisions")).unwrap();
    std::fs::remove_file(fx.home.join("data/sessions.csv")).unwrap();

    let svc = fx.service();
    assert!(svc.status().decision.contains("Tablet area"), "{}", svc.status().decision);
    assert!(!fx.home.join("reports").exists());
    assert!(!fx.home.join("decisions").exists());
    assert!(!fx.home.join("data/sessions.csv").exists());
}

#[test]
fn starting_on_a_new_home_creates_no_folders() {
    let fx = Fixture::new("nofolders");
    let _svc = fx.service();
    assert!(!fx.home.join("data").exists());
}
