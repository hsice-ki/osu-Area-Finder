# OSU-Area-Finder

`osu-area` measures your osu! circle-aim accuracy from replays, predicts it for each session, backtests that prediction on every past map, and uses the result to decide whether your tablet area should change.

It is written in Rust and needs nothing else installed. There are two programs:

- `osu-area-tray`: the background app. On Windows it has no window and sits in the notification area (the hidden icons menu).
- `osu-area`: the command-line tool.

## Build

```
cargo build --release
```

The programs are in `target/release/`. Every push also builds Windows `.exe` files on GitHub: open the latest run under the repository's Actions tab and download `osu-area-windows`.

## Background app

Run `osu-area-tray`. It then works on its own:

- **Finds osu!** by looking for the running game, and remembers its folder, so it keeps watching after osu! closes.
- **Saves every replay.** osu! writes a replay for each local score into `Data/r`. Each new one, and anything you export to `Replays`, is copied to the app's `replays` folder and analysed.
- **Watches beatmaps.** A replay for a map that is not in `Songs` yet is kept and analysed once the map appears.
- **Reads the tablet area** from OpenTabletDriver's settings and logs it with each play.
- **Updates the decision** after every new play.

Right-click the tray icon for:

- the current state: osu!, tablet area, plays logged, and the latest decision;
- **Check now**: run the decision again;
- **Apply recommended area**: change the area in OpenTabletDriver, available only when a change is recommended;
- **Apply area changes automatically**: off by default. When on, a recommended area is applied by itself, but never while osu! is running;
- **Start when I sign in**;
- **Open latest report**, **Open data folder**, **Quit**.

Files are kept in `%LOCALAPPDATA%\osu-area` (`~/.local/share/osu-area` on Linux). `config.json` there holds the settings; `service.log` records what the app did.

The same things are available from the command line:

```
osu-area status              what the app sees right now
osu-area service             run the background service in a console window
osu-area startup on|off      start the tray app at sign-in (Windows)
osu-area tablet              show the tablet driver's area
osu-area tablet --set 100x62.5
```

`status` and `tablet` (without `--set`) only read: they write no files, ingest no replays and change no area. `service` and the tray app write the report and decision once when they start, and then again after each new play.

### Simulated area suggestions

Besides the gate (which only compares areas you have played on), the app re-judges your saved replays as if they were played on other areas, and suggests the one with the best predicted 300 rate. Two models, each shown in the tray menu with its own **Apply ... area** item:

- **Smooth path + jitter:** keeps your intended cursor path and scales only the fast jitter by the area ratio (a smaller area amplifies it). It assumes you adapt your arm movement to the new area.
- **Cursor rescale:** scales the whole cursor path. It assumes your hand moves exactly as before, so it leans toward the area you already use.

A suggestion needs at least `min_gain_pp` predicted gain and a 95% lower bound above zero (bootstrap over whole sessions). Candidates keep your current width-to-height ratio. Replays are read from the app's `replays` folder, so only plays saved there count. Both are estimates, not measurements: try a suggested area before trusting it. Auto-apply does not use them; apply them from the tray.

Each model has its own block in `config.json` (`sim_jitter`, `sim_rescale`): `enabled`, `min_width_mm`, `max_width_mm`, `step_mm`, `min_plays`, `min_gain_pp`, and `smooth_ms` (jitter model only: the window that separates the smooth path from jitter).

### Limits of the background app

- **Not yet run on Windows.** The Windows code is type-checked and the service logic is tested against a fake osu! folder, but the tray icon, the startup entry and the real OpenTabletDriver have not been tried.
- **Failed and quit plays are not saved by osu!**, so there is no replay to pick up. Only plays that produce a local score are saved.
- **osu!lazer** keeps maps and replays in its own store. Only replays you export are seen, and `songs_dir` in `config.json` must point to a folder of `.osu` files.
- **Tablet area changes** are written to OpenTabletDriver's `settings.json` (a backup is kept next to it), and the driver's console tool is asked to load it. If that fails, restart OpenTabletDriver. The area's centre is kept; only width and height change.
- The area is read from the saved settings, so an area changed in OpenTabletDriver but not saved is not seen.
- Other tablet drivers are not supported. Without OpenTabletDriver, set `area_w_mm` and `area_h_mm` in `config.json`.

## Use from the command line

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

- **Circle-aim object:** a circle or a slider's head (its first click) that is at least 2 radii (`--jump-thresh`) from where the previous object ended. For a slider, that is the end of its path. Slider bodies and spinners are not judged.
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

Otherwise the answer is "keep the current area", with the reason. Only areas you have actually played on are compared, so with a single logged area the gate stays closed. The tablet area is only changed when you choose **Apply recommended area**, run `osu-area tablet --set`, or turn on automatic changes.

## Limits

- Stack offsets are ignored and slider bodies are not followed.
- A slider head is judged on timing like a circle. osu!stable itself gives a slider head full marks for any click inside the hit window, so this is stricter than the in-game result.
- Mods: HR, EZ, DT/NC and HT are handled. Lazer-only mods that change difficulty are not visible in the replay's mod field.
- Relax, Autopilot, Auto and non-standard game modes are skipped.
- The hit reconstruction has only been tested on generated replays. Check a few real plays against the in-game result screen before trusting the numbers.
- An area effect can be confused with improving over time, because area changes happen at particular dates.

## Tests

```
cargo test
```
