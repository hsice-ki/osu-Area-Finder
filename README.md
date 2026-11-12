# OSU-Area-Finder

`osu-area` measures your osu! circle-aim accuracy from replays, predicts it for each session, backtests that prediction on every past map, and uses the result to decide whether your tablet area should change.

It is a single Rust binary with no runtime dependencies.

## Build

```
cargo build --release
```

The binary is `target/release/osu-area` (`osu-area.exe` on Windows).

## Use

1. Ingest replays. The first time, say which tablet area you play on (width x height in mm):

   ```
   osu-area ingest --replays path/to/Replays --songs path/to/Songs --area 100x62.5
   ```

   Later runs reuse the last logged area and skip replays already ingested. Pass `--area` again only when you actually change your area, and only for the replays played on the new one.

2. Get the decision:

   ```
   osu-area decide
   ```

   This prints the last session's actual accuracy next to what was predicted for it, which predictor is trusted, and whether to keep or change the tablet area. It writes `reports/backtest_<date>.md` and `decisions/decision_<date>.json`.

`osu-area backtest` writes the report without a decision. `osu-area <command> --help` lists the thresholds you can change.

## What it measures

- **Circle-aim object:** a circle that follows another circle at a distance of at least 2 radii (`--jump-thresh`). Sliders and spinners are left out.
- **300 rate:** the share of circle-aim objects hit as a 300.
- **Cursor error:** the mean distance from the cursor to the circle centre, in radii.
- **Session:** plays with less than 60 minutes between them (`--session-gap-min`).

Replays don't store a judgement per object, so hits are rebuilt from the cursor path and key presses using the map's hit windows and circle size.

## How the decision is made

Two predictors estimate each play's 300 rate before the session it belongs to, using only earlier sessions:

- **B0, the baseline:** a weighted average of your recent plays.
- **C1, the candidate:** a ridge regression on map features (CS, OD, AR, BPM, jump distance, required cursor speed), your recent accuracy, and the tablet area.

**Predictor gate.** C1 replaces B0 only if all of these hold over the backtest:

- at least 30 plays were scored by both;
- C1's mean absolute error is at least 1 percentage point lower;
- the 95% interval of that improvement excludes zero (bootstrap over whole sessions);
- C1's calibration slope is between 0.8 and 1.2.

**Area gate.** A different area is recommended only if:

- the predictor gate passed;
- at least two areas have 10 or more plays each, including the current one;
- another logged area is predicted to be at least 1 percentage point better, with a 95% lower bound above zero.

Otherwise the answer is "keep the current area", with the reason. Only areas you have actually played on are compared, so with a single logged area the gate stays closed. The tool never changes tablet or osu! settings itself.

## Limits

- Stack offsets are ignored and slider bodies are not followed.
- Mods: HR, EZ, DT/NC and HT are handled. Lazer-only mods that change difficulty are not visible in the replay's mod field.
- Relax, Autopilot, Auto and non-standard game modes are skipped.
- The hit reconstruction has only been tested on generated replays. Check a few real plays against the in-game result screen before trusting the numbers.
- An area effect can be confused with improving over time, because area changes happen at particular dates.

## Tests

```
cargo test
```
