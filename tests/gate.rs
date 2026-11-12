//! Backtest and gate behaviour on synthetic play histories with known effects.

use osu_area::backtest::{self, Config};
use osu_area::gate::{self, Thresholds};
use osu_area::store::Play;
use osu_area::util::Rng;

const AREA_A: (f64, f64) = (100.0, 60.0);
const AREA_B: (f64, f64) = (80.0, 48.0);

/// `sessions` sessions of 5 plays, one session per day.
/// accuracy = 0.85 - jump_effect * (jump_mean - 4) + area_effect (on AREA_A) + noise
fn history(seed: u64, sessions: usize, jump_effect: f64, area_effect: f64, two_areas: bool) -> Vec<Play> {
    let mut rng = Rng::new(seed);
    let mut plays = Vec::new();
    for s in 0..sessions {
        let on_a = !two_areas || rng.f64() < 0.5;
        let (w, h) = if on_a { AREA_A } else { AREA_B };
        for k in 0..5 {
            let jump = 2.0 + 4.0 * rng.f64();
            let acc = 0.85 - jump_effect * (jump - 4.0)
                + if on_a && two_areas { area_effect } else { 0.0 }
                + 0.02 * rng.normal();
            let n_aim = 200;
            let acc = acc.clamp(0.0, 1.0);
            plays.push(Play {
                replay_id: format!("r{s}-{k}"),
                timestamp: 1_600_000_000 + s as i64 * 86_400 + k as i64 * 600,
                area_w_mm: w,
                area_h_mm: h,
                n_objects: 400,
                n_aim,
                n300_aim: (acc * n_aim as f64).round() as usize,
                acc300: acc,
                norm_err: 0.4,
                cs: 4.0,
                od: 8.0 + rng.f64(),
                ar: 9.0,
                bpm: 160.0 + 40.0 * rng.f64(),
                radius: 36.48,
                jump_mean: jump,
                jump_p90: jump * 1.3 + 0.2 * rng.f64(),
                vel_mean: 0.5 + rng.f64(),
                ..Default::default()
            });
        }
    }
    plays
}

fn decide(plays: &[Play]) -> (backtest::Comparison, gate::PredictorDecision, gate::AreaDecision) {
    let cfg = Config::default();
    let th = Thresholds::default();
    let bt = backtest::run(plays, &cfg);
    let cmp = backtest::compare(&bt, &cfg);
    let pd = gate::predictor_gate(&cmp, &th);
    let ad = gate::area_gate(plays, &bt, &cfg, &th, pd.pass);
    (cmp, pd, ad)
}

#[test]
fn sessions_are_split_by_time_gap() {
    let plays = history(1, 6, 0.05, 0.0, false);
    let bt = backtest::run(&plays, &Config::default());
    assert_eq!(bt.sessions.len(), 6);
    assert!(bt.sessions.iter().all(|s| s.n_plays == 5 && s.n_aim == 1000));
    // Nothing to predict from before the first session.
    assert!(bt.sessions[0].pred_b0.is_none());
    assert!(bt.sessions[1].pred_b0.is_some());
    // The candidate waits for 20 training plays that themselves had a baseline.
    assert!(bt.sessions[4].pred_c1.is_none());
    assert!(bt.sessions[5].pred_c1.is_some());
}

#[test]
fn predictions_never_use_the_session_being_predicted_or_later() {
    let plays = history(2, 40, 0.05, 0.0, false);
    let cfg = Config::default();
    let before = backtest::run(&plays, &cfg);

    // Rewrite every outcome from session 25 onward, and every feature after it.
    let mut changed = plays.clone();
    for (i, p) in changed.iter_mut().enumerate() {
        let session = i / 5;
        if session >= 25 {
            p.acc300 = 0.123;
            p.n300_aim = 1;
        }
        if session > 25 {
            p.jump_mean = 99.0;
            p.bpm = 1.0;
        }
    }
    let after = backtest::run(&changed, &cfg);
    for (a, b) in before.preds.iter().zip(&after.preds) {
        if a.session <= 25 {
            assert_eq!(a.b0, b.b0, "session {}", a.session);
            assert_eq!(a.c1, b.c1, "session {}", a.session);
        }
    }
    // And the later sessions really did change, so the test can fail.
    assert_ne!(before.preds.last().unwrap().b0, after.preds.last().unwrap().b0);
}

#[test]
fn candidate_wins_when_map_features_explain_accuracy() {
    let plays = history(3, 60, 0.05, 0.0, false);
    let (cmp, pd, ad) = decide(&plays);
    assert!(pd.pass, "{:?}", pd.checks);
    assert_eq!(pd.active, "C1");
    assert!(cmp.mae_c1_pp.unwrap() < cmp.mae_b0_pp.unwrap() - 1.0);
    assert!(cmp.ci_hi_pp.unwrap() < 0.0);
    // One area only: the area gate must stay closed.
    assert!(ad.recommended.is_none());
    assert_eq!(ad.current, "100.00x60.00");
    assert!(ad.checks.iter().any(|c| c.name == "area has varied" && !c.pass));
}

#[test]
fn baseline_stays_when_features_explain_nothing() {
    for seed in [4, 5, 6, 7, 8] {
        let plays = history(seed, 60, 0.0, 0.0, true);
        let (_, pd, ad) = decide(&plays);
        assert!(!pd.pass, "seed {seed}: {:?}", pd.checks);
        assert_eq!(pd.active, "B0");
        assert!(ad.recommended.is_none(), "seed {seed}");
    }
}

#[test]
fn too_little_data_keeps_everything() {
    let plays = history(9, 8, 0.05, 0.05, true);
    let (cmp, pd, ad) = decide(&plays);
    assert!(cmp.n_paired < 30);
    assert!(!pd.pass);
    assert!(ad.recommended.is_none());
}

/// Put the most recent session on area B so that B is the current area.
fn end_on_b(mut plays: Vec<Play>) -> Vec<Play> {
    let n = plays.len();
    for p in &mut plays[n - 5..] {
        p.area_w_mm = AREA_B.0;
        p.area_h_mm = AREA_B.1;
    }
    plays
}

#[test]
fn area_change_is_recommended_when_the_other_area_is_really_better() {
    // Area A is 5 pp better, and the player is currently on B.
    let mut plays = end_on_b(history(10, 80, 0.05, 0.05, true));
    let n = plays.len();
    for p in &mut plays[n - 5..] {
        p.acc300 = (p.acc300 - 0.05).max(0.0);
    }
    let (_, pd, ad) = decide(&plays);
    assert!(pd.pass, "{:?}", pd.checks);
    assert_eq!(ad.current, "80.00x48.00");
    assert_eq!(ad.recommended.as_deref(), Some("100.00x60.00"), "{:?}", ad.checks);
    let c = &ad.candidates[0];
    assert!((c.gain_pp.unwrap() - 5.0).abs() < 1.5, "gain {:?}", c.gain_pp);
}

#[test]
fn area_is_kept_when_the_other_area_is_worse_or_no_different() {
    // Area A is 5 pp worse than the current area B.
    let (_, pd, ad) = decide(&end_on_b(history(11, 80, 0.05, -0.05, true)));
    assert!(pd.pass);
    assert!(ad.recommended.is_none(), "{:?}", ad.checks);

    // No area effect at all: must not recommend, across several seeds.
    for seed in [12, 13, 14, 15, 16] {
        let (_, pd, ad) = decide(&end_on_b(history(seed, 80, 0.05, 0.0, true)));
        assert!(pd.pass, "seed {seed}");
        assert!(ad.recommended.is_none(), "seed {seed}: {:?}", ad.checks);
    }
}
