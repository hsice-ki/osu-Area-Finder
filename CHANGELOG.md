# Changelog

## Unreleased

### Added

- **Simulated area suggestions.** Saved replays are re-judged at other tablet areas with two models (smooth path + jitter, and plain cursor rescale). Each has its own `config.json` block and tray items. See the README.

## 0.3.0

Released from PR #3 (refactor) and PR #4 (version bump).

### Fixed

- **Lost plays after a crash.** Replays were marked seen before their plays were saved. A crash in between left the replay marked seen but never logged, so it was never retried. Plays are now saved first. After a crash the replay is re-read and found as a duplicate.
- **`status` wrote files.** It wrote the report and decision, could create the `data` folder, and could ingest replays. `status` and `tablet` (without `--set`) now write nothing. `service` and the tray app still write the report and decision once at startup, through an explicit `decide()` call.
- **`status` auto-applied the tablet area.** Read-only means read-only, so `status` no longer applies a recommended area.
- **Seen-replay file not saved on some changes.** It was saved only when the number of entries changed. A replay whose size or modification time changed was handled but not saved. It is now saved whenever a replay was handled.

### Changed

- **`Service::tick` split into phases** (`detect_osu`, `read_driver_area`, `resolve_area`, `ingest_new`, `auto_apply`). It was one 110-line function mixing six concerns, with `status.message` written from six places.
- **Seen-replay CSV moved to `store.rs`** (`load_seen`, `save_seen`). Persistence belongs in the store, not in the service.
- **CLI defaults come from `Thresholds::default()` and `backtest::Config::default()`.** The same numbers were hardcoded in two places and could drift apart.
- **`ingest::Counts` tallies the `ingest` command's outcomes.** The match was written out inline.
- **Area-gate bootstrap extracted to `bootstrap_gains`.** `area_gate` was 138 lines. The RNG call order is unchanged, so results are identical.
- **`running_text` helper** replaces three copies of the "running" / "not running" logic.
- **Startup no longer creates folders.** The `data` folder is created only when ingest writes.

### Added

- Tests for read-only `tick`, for startup writing no reports, and for a new home getting no folders. 37 tests in total.

### Not changed, on purpose

- `Status.area_source` stays `&'static str` and `Status.recommended` stays `Option<String>`. The public test API and the decision JSON format depend on these types. Changing them is a separate change.
- The area is still passed as a `(f64, f64)` tuple. A `TabletArea`-like type would remove the unit ambiguity, but it touches the ingest, gate and service signatures together.

## 0.2.0

Withdrawn. This was a pre-release built before PR #3 was squashed. It was deleted and not used.

## 0.1.0

Initial code (`d135953`, `008a20b`, `a31f75d`). Circle-aim accuracy from replays, a backtest of both predictors, the tablet-area gate, the command-line tool, and the Windows tray app. `Cargo.toml` kept `0.1.0` until 0.3.0.
