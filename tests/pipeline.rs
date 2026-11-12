//! Beatmap + replay -> circle-aim metrics, on a hand-built map and replay.

use osu_area::analyze::{analyze, MOD_HR};
use osu_area::replay::{self, Frame, Replay};
use osu_area::{beatmap, util};

// CS 4 -> radius 36.48 px, so a circle-aim jump is >= 72.96 px.
// OD 8 -> 300 window 32 ms, 50 window 120 ms.
const MAP: &str = "osu file format v14

[General]
Mode: 0

[Metadata]
Title:Fixture
Artist:Nobody
Version:Test

[Difficulty]
CircleSize:4
OverallDifficulty:8
ApproachRate:9

[TimingPoints]
0,300,4,2,0,50,1,0

[HitObjects]
100,100,1000,1,0,0:0:0:0:
300,100,1500,1,0,0:0:0:0:
310,100,1700,1,0,0:0:0:0:
100,300,2200,1,0,0:0:0:0:
200,200,2700,2,0,L|300:200,1,100
400,300,3200,1,0,0:0:0:0:
100,100,3700,1,0,0:0:0:0:
400,100,4200,1,0,0:0:0:0:
";

/// A press at (x, y) at time t, released 20 ms later.
fn press(frames: &mut Vec<Frame>, t: i64, x: f32, y: f32) {
    frames.push(Frame { time: t, x, y, keys: 5 });
    frames.push(Frame { time: t + 20, x, y, keys: 0 });
}

fn fixture_replay(mods: u32, flip: bool) -> Replay {
    let fy = |y: f32| if flip { 384.0 - y } else { y };
    let mut f = vec![Frame { time: 0, x: 256.0, y: 192.0, keys: 0 }];
    press(&mut f, 1000, 100.0, fy(100.0)); // first circle: not an aim object
    press(&mut f, 1510, 300.0, fy(100.0) + 18.24); // aim: 300, half a radius off
    press(&mut f, 1700, 310.0, fy(100.0)); // 10 px from previous: not aim
    press(&mut f, 2250, 100.0, fy(300.0)); // aim: 50 ms late -> not a 300
    press(&mut f, 2700, 200.0, fy(200.0)); // slider head
    press(&mut f, 3200, 400.0, fy(300.0)); // follows a slider: not aim
    press(&mut f, 3700, 150.0, fy(100.0)); // aim: 50 px off -> miss
    press(&mut f, 4200, 400.0, fy(100.0)); // aim: perfect 300
    f.push(Frame { time: 4500, x: 400.0, y: fy(100.0), keys: 0 });
    Replay {
        mode: 0,
        version: 20_230_101,
        beatmap_md5: beatmap::md5_hex(MAP.as_bytes()),
        player: "tester".into(),
        mods,
        timestamp: 1_700_000_000,
        frames: f,
        ..Default::default()
    }
}

#[test]
fn metrics_from_osr_bytes() {
    let bm = beatmap::parse(MAP).unwrap();
    // Go through the real file format, not just the in-memory struct.
    let bytes = replay::encode(&fixture_replay(0, false)).unwrap();
    let rp = replay::parse(&bytes).unwrap();
    assert_eq!(rp.beatmap_md5, beatmap::md5_hex(MAP.as_bytes()));
    assert_eq!(util::iso(rp.timestamp), "2023-11-14T22:13:20Z");

    let m = analyze(&bm, &rp, 2.0).unwrap();
    assert_eq!(m.n_objects, 8);
    assert_eq!(m.n_aim, 4);
    assert_eq!(m.n300_aim, 2);
    assert_eq!(m.n_miss_aim, 1);
    assert!((m.acc300 - 0.5).abs() < 1e-12);
    let expect_err = (0.5 + 0.0 + 50.0 / 36.48 + 0.0) / 4.0;
    assert!((m.norm_err - expect_err).abs() < 1e-4, "{} vs {expect_err}", m.norm_err);
    assert!((m.radius - 36.48).abs() < 1e-9);
    assert!((m.bpm - 200.0).abs() < 1e-9);
    // Jumps: 200, 290.0, 360.6, 300 px.
    let jm = (200.0 + (210.0f64.powi(2) + 200.0f64.powi(2)).sqrt() + (300.0f64.powi(2) + 200.0f64.powi(2)).sqrt() + 300.0)
        / 4.0
        / 36.48;
    assert!((m.jump_mean - jm).abs() < 1e-9);
}

#[test]
fn jump_threshold_changes_what_counts() {
    let bm = beatmap::parse(MAP).unwrap();
    let rp = fixture_replay(0, false);
    // 0.2 radii = 7.3 px, so the 10 px step now counts too.
    assert_eq!(analyze(&bm, &rp, 0.2).unwrap().n_aim, 5);
    // Nothing is 20 radii apart.
    assert_eq!(analyze(&bm, &rp, 20.0).unwrap().n_aim, 0);
}

#[test]
fn hard_rock_flips_the_map_and_shrinks_circles() {
    let bm = beatmap::parse(MAP).unwrap();
    let m = analyze(&bm, &fixture_replay(MOD_HR, true), 2.0).unwrap();
    assert!((m.cs - 5.2).abs() < 1e-9);
    assert!((m.od - 10.0).abs() < 1e-9);
    // Presses on the flipped positions still land. OD 10 makes the 300
    // window 20 ms, so the +10 ms press is still a 300 and +50 ms is not.
    assert_eq!(m.n_aim, 4);
    assert_eq!(m.n300_aim, 2);
    // Without flipping, the same cursor path would miss everything.
    let wrong = analyze(&bm, &fixture_replay(MOD_HR, false), 2.0).unwrap();
    assert_eq!(wrong.n300_aim, 0);
}

#[test]
fn replay_that_stops_early_only_counts_reached_objects() {
    let bm = beatmap::parse(MAP).unwrap();
    let mut rp = fixture_replay(0, false);
    rp.frames.retain(|f| f.time <= 2300);
    let m = analyze(&bm, &rp, 2.0).unwrap();
    assert_eq!(m.n_objects, 4);
    assert_eq!(m.n_aim, 2);
    assert_eq!(m.n_miss_aim, 0);
}
