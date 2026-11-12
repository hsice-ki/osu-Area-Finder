//! Minimal `.osu` parser and a Songs-folder index keyed by beatmap MD5.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Circle,
    Slider,
    Spinner,
}

#[derive(Clone, Debug)]
pub struct HitObject {
    pub x: f64,
    pub y: f64,
    pub time: f64,
    pub kind: Kind,
    /// Where and when the object ends. Same as the start for a circle; the
    /// far end of the path (or the head again, after an even number of
    /// passes) for a slider.
    pub end_x: f64,
    pub end_y: f64,
    pub end_time: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Beatmap {
    pub title: String,
    pub artist: String,
    pub version: String,
    pub mode: u8,
    pub cs: f64,
    pub od: f64,
    pub ar: f64,
    /// BPM of the timing section that covers the most map time.
    pub bpm: f64,
    pub objects: Vec<HitObject>,
}

/// Circle radius in osu! pixels.
pub fn radius(cs: f64) -> f64 {
    54.4 - 4.48 * cs
}

pub fn parse(text: &str) -> Result<Beatmap> {
    let mut bm = Beatmap {
        cs: 5.0,
        od: 5.0,
        ar: f64::NAN,
        ..Default::default()
    };
    let mut section = String::new();
    // (time, beat length) of uninherited timing points
    let mut timing: Vec<(f64, f64)> = Vec::new();
    // Every timing point, inherited ones included (negative beat length).
    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut slider_multiplier = 1.4;
    // (object index, curve text, passes, pixel length)
    let mut sliders: Vec<(usize, String, f64, f64)> = Vec::new();

    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            continue;
        }
        match section.as_str() {
            "General" | "Metadata" | "Difficulty" => {
                let Some((k, v)) = line.split_once(':') else { continue };
                let v = v.trim();
                match k.trim() {
                    "Mode" => bm.mode = v.parse().unwrap_or(0),
                    "Title" => bm.title = v.to_string(),
                    "Artist" => bm.artist = v.to_string(),
                    "Version" => bm.version = v.to_string(),
                    "CircleSize" => bm.cs = v.parse().unwrap_or(5.0),
                    "OverallDifficulty" => bm.od = v.parse().unwrap_or(5.0),
                    "ApproachRate" => bm.ar = v.parse().unwrap_or(f64::NAN),
                    "SliderMultiplier" => slider_multiplier = v.parse().unwrap_or(1.4),
                    _ => {}
                }
            }
            "TimingPoints" => {
                let f: Vec<&str> = line.split(',').collect();
                if f.len() >= 2 {
                    if let (Ok(t), Ok(bl)) = (f[0].trim().parse::<f64>(), f[1].trim().parse::<f64>()) {
                        if bl > 0.0 {
                            timing.push((t, bl));
                        }
                        if bl != 0.0 && bl.is_finite() {
                            points.push((t, bl));
                        }
                    }
                }
            }
            "HitObjects" => {
                let f: Vec<&str> = line.split(',').collect();
                if f.len() < 4 {
                    continue;
                }
                let (Ok(x), Ok(y), Ok(time), Ok(ty)) = (
                    f[0].trim().parse::<f64>(),
                    f[1].trim().parse::<f64>(),
                    f[2].trim().parse::<f64>(),
                    f[3].trim().parse::<u32>(),
                ) else {
                    continue;
                };
                let kind = if ty & 1 != 0 {
                    Kind::Circle
                } else if ty & 2 != 0 {
                    Kind::Slider
                } else if ty & 8 != 0 {
                    Kind::Spinner
                } else {
                    continue;
                };
                let mut obj = HitObject { x, y, time, kind, end_x: x, end_y: y, end_time: time };
                match kind {
                    Kind::Slider if f.len() >= 8 => {
                        let slides = f[6].trim().parse::<f64>().unwrap_or(1.0).max(1.0);
                        let length = f[7].trim().parse::<f64>().unwrap_or(0.0);
                        sliders.push((bm.objects.len(), f[5].to_string(), slides, length));
                    }
                    Kind::Spinner if f.len() >= 6 => {
                        obj.end_time = f[5].trim().parse::<f64>().unwrap_or(time).max(time);
                    }
                    _ => {}
                }
                bm.objects.push(obj);
            }
            _ => {}
        }
    }
    if bm.ar.is_nan() {
        // Old maps have no ApproachRate; osu! uses OD in that case.
        bm.ar = bm.od;
    }

    // Slider ends need the timing points, which may come later in the file.
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    timing.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (i, curve, slides, length) in sliders {
        let o = &mut bm.objects[i];
        // An even number of passes brings the slider back to its head.
        if slides as u64 % 2 == 1 {
            (o.end_x, o.end_y) = slider_end((o.x, o.y), &curve, length);
        }
        let beat = timing.iter().rev().find(|p| p.0 <= o.time).or(timing.first()).map(|p| p.1);
        let sv = match points.iter().rev().find(|p| p.0 <= o.time) {
            Some(&(_, bl)) if bl < 0.0 => (-100.0 / bl).clamp(0.1, 10.0),
            _ => 1.0,
        };
        if let Some(beat) = beat.filter(|_| slider_multiplier > 0.0) {
            o.end_time = o.time + length * slides / (100.0 * slider_multiplier * sv) * beat;
        }
    }
    bm.objects.sort_by(|a, b| a.time.total_cmp(&b.time));

    // Dominant BPM: the beat length that is active for the longest time.
    let end = bm.objects.last().map(|o| o.time).unwrap_or(0.0);
    let mut best = (0.0f64, 0.0f64);
    let mut totals: Vec<(f64, f64)> = Vec::new();
    for (i, &(t, bl)) in timing.iter().enumerate() {
        let next = timing.get(i + 1).map(|n| n.0).unwrap_or(end.max(t));
        let dur = (next - t).max(0.0) + 1.0;
        match totals.iter_mut().find(|e| (e.0 - bl).abs() < 1e-6) {
            Some(e) => e.1 += dur,
            None => totals.push((bl, dur)),
        }
    }
    for (bl, dur) in totals {
        if dur > best.1 {
            best = (bl, dur);
        }
    }
    bm.bpm = if best.0 > 0.0 { 60_000.0 / best.0 } else { 0.0 };
    Ok(bm)
}

type Pt = (f64, f64);

fn lerp(a: Pt, b: Pt, t: f64) -> Pt {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

fn dist(a: Pt, b: Pt) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

const CURVE_STEPS: usize = 50;

fn bezier(ctrl: &[Pt], out: &mut Vec<Pt>) {
    for s in 1..=CURVE_STEPS {
        let t = s as f64 / CURVE_STEPS as f64;
        let mut tmp = ctrl.to_vec();
        for k in 1..tmp.len() {
            for i in 0..tmp.len() - k {
                tmp[i] = lerp(tmp[i], tmp[i + 1], t);
            }
        }
        out.push(tmp[0]);
    }
}

fn catmull(p0: Pt, p1: Pt, p2: Pt, p3: Pt, t: f64) -> Pt {
    let f = |a: f64, b: f64, c: f64, d: f64| {
        0.5 * (2.0 * b + (c - a) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t + (3.0 * b - a - 3.0 * c + d) * t * t * t)
    };
    (f(p0.0, p1.0, p2.0, p3.0), f(p0.1, p1.1, p2.1, p3.1))
}

/// The point `length` px along a polyline. A path shorter than `length` is
/// continued in the direction of its last segment.
fn point_along(poly: &[Pt], length: f64) -> Pt {
    let mut left = length;
    let mut last: Option<(Pt, Pt)> = None;
    for w in poly.windows(2) {
        let d = dist(w[0], w[1]);
        if d <= 1e-9 {
            continue;
        }
        if left <= d {
            return lerp(w[0], w[1], left / d);
        }
        left -= d;
        last = Some((w[0], w[1]));
    }
    match last {
        Some((a, b)) => lerp(a, b, 1.0 + left / dist(a, b)),
        None => poly[0],
    }
}

/// End of a circular arc through three points, `length` px from `a`.
fn arc_end(a: Pt, b: Pt, c: Pt, length: f64) -> Option<Pt> {
    let d = 2.0 * (a.0 * (b.1 - c.1) + b.0 * (c.1 - a.1) + c.0 * (a.1 - b.1));
    if d.abs() < 1e-6 {
        return None; // the points are in a line
    }
    let sq = |p: Pt| p.0 * p.0 + p.1 * p.1;
    let centre = (
        (sq(a) * (b.1 - c.1) + sq(b) * (c.1 - a.1) + sq(c) * (a.1 - b.1)) / d,
        (sq(a) * (c.0 - b.0) + sq(b) * (a.0 - c.0) + sq(c) * (b.0 - a.0)) / d,
    );
    let r = dist(a, centre);
    let cross = (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0);
    let angle = (a.1 - centre.1).atan2(a.0 - centre.0) + cross.signum() * length / r;
    Some((centre.0 + r * angle.cos(), centre.1 + r * angle.sin()))
}

/// Where a slider's path ends, given its head, the curve text from the
/// `.osu` line (e.g. `B|200:100|300:150`) and its pixel length.
pub fn slider_end(head: Pt, curve: &str, length: f64) -> Pt {
    let mut parts = curve.split('|');
    let kind = parts.next().and_then(|t| t.trim().chars().next()).unwrap_or('L');
    let mut pts = vec![head];
    for p in parts {
        if let Some((x, y)) = p.split_once(':') {
            if let (Ok(x), Ok(y)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>()) {
                pts.push((x, y));
            }
        }
    }
    if pts.len() < 2 || length <= 0.0 || !length.is_finite() {
        return head;
    }
    if kind == 'P' && pts.len() == 3 {
        if let Some(end) = arc_end(pts[0], pts[1], pts[2], length) {
            return end;
        }
    }
    let mut poly = vec![pts[0]];
    match kind {
        'L' => poly = pts,
        'C' => {
            let n = pts.len();
            for i in 0..n - 1 {
                let (p0, p3) = (pts[i.saturating_sub(1)], pts[(i + 2).min(n - 1)]);
                for s in 1..=CURVE_STEPS {
                    poly.push(catmull(p0, pts[i], pts[i + 1], p3, s as f64 / CURVE_STEPS as f64));
                }
            }
        }
        _ => {
            // Bezier; a repeated point starts a new piece.
            let mut start = 0;
            for i in 1..=pts.len() {
                if i == pts.len() || pts[i] == pts[i - 1] {
                    if i - start >= 2 {
                        bezier(&pts[start..i], &mut poly);
                    }
                    start = i;
                }
            }
        }
    }
    point_along(&poly, length)
}

pub fn md5_hex(bytes: &[u8]) -> String {
    format!("{:x}", md5::compute(bytes))
}

/// Maps the MD5 of each `.osu` file (what a replay stores) to its path.
pub struct SongIndex {
    pub map: HashMap<String, PathBuf>,
}

fn walk(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, ext, out);
        } else if p
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case(ext))
        {
            out.push(p);
        }
    }
}

/// All files with the given extension under `path` (or `path` itself if it is a file).
pub fn find_files(path: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if path.is_file() {
        out.push(path.to_path_buf());
    } else {
        walk(path, ext, &mut out);
    }
    out.sort();
    out
}

/// Index every `.osu` under `dir`. Hashes are cached in `cache` (keyed by
/// path, size and modification time) so later runs only hash new files.
pub fn index_songs(dir: &Path, cache: Option<&Path>) -> Result<SongIndex> {
    let mut cached: HashMap<String, (u64, u64, String)> = HashMap::new();
    if let Some(c) = cache.filter(|c| c.exists()) {
        let mut rdr = csv::ReaderBuilder::new().has_headers(false).from_path(c)?;
        for rec in rdr.records().flatten() {
            if rec.len() == 4 {
                if let (Ok(size), Ok(mtime)) = (rec[1].parse(), rec[2].parse()) {
                    cached.insert(rec[0].to_string(), (size, mtime, rec[3].to_string()));
                }
            }
        }
    }

    let mut map = HashMap::new();
    let mut rows: Vec<[String; 4]> = Vec::new();
    for path in find_files(dir, "osu") {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let size = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = path.to_string_lossy().to_string();
        let hash = match cached.get(&key) {
            Some((s, m, h)) if *s == size && *m == mtime => h.clone(),
            _ => match std::fs::read(&path) {
                Ok(bytes) => md5_hex(&bytes),
                Err(_) => continue,
            },
        };
        rows.push([key, size.to_string(), mtime.to_string(), hash.clone()]);
        map.insert(hash, path);
    }

    if let Some(c) = cache {
        let mut w = csv::WriterBuilder::new()
            .has_headers(false)
            .from_path(c)
            .with_context(|| format!("writing {}", c.display()))?;
        for r in &rows {
            w.write_record(r)?;
        }
        w.flush()?;
    }
    Ok(SongIndex { map })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: &str = "osu file format v14\n\n[General]\nMode: 0\n\n[Metadata]\nTitle:Test, Song\nArtist:Someone\nVersion:Insane\n\n[Difficulty]\nCircleSize:4\nOverallDifficulty:8\nApproachRate:9\n\n[TimingPoints]\n0,300,4,2,0,50,1,0\n500,-50,4,2,0,50,0,0\n60000,400,4,2,0,50,1,0\n\n[HitObjects]\n100,100,1000,1,0,0:0:0:0:\n300,100,1500,5,0,0:0:0:0:\n200,200,2000,2,0,L|300:200,1,100\n256,192,3000,12,0,5000,0:0:0:0:\n";

    #[test]
    fn parses_fixture() {
        let bm = parse(MAP).unwrap();
        assert_eq!(bm.title, "Test, Song");
        assert_eq!(bm.version, "Insane");
        assert_eq!((bm.cs, bm.od, bm.ar), (4.0, 8.0, 9.0));
        assert_eq!(bm.objects.len(), 4);
        assert_eq!(bm.objects[0].kind, Kind::Circle);
        assert_eq!(bm.objects[1].kind, Kind::Circle); // new-combo bit set
        assert_eq!(bm.objects[2].kind, Kind::Slider);
        assert_eq!(bm.objects[3].kind, Kind::Spinner);
        assert!((bm.bpm - 200.0).abs() < 1e-9);
        assert!((radius(bm.cs) - 36.48).abs() < 1e-9);
    }

    #[test]
    fn slider_ends() {
        let close = |a: Pt, b: Pt| dist(a, b) < 0.5;
        // Straight line, cut at its length and continued past its last point.
        assert!(close(slider_end((0.0, 0.0), "L|100:0", 60.0), (60.0, 0.0)));
        assert!(close(slider_end((0.0, 0.0), "L|100:0", 150.0), (150.0, 0.0)));
        assert!(close(slider_end((0.0, 0.0), "L|100:0|100:100", 150.0), (100.0, 50.0)));
        // Quarter of a circle of radius 100 around the origin.
        let quarter = std::f64::consts::PI * 50.0;
        assert!(close(slider_end((100.0, 0.0), "P|0:100|-100:0", quarter), (0.0, 100.0)));
        // Three points in a line cannot be an arc: treated as a curve along the line.
        assert!(close(slider_end((0.0, 0.0), "P|50:0|100:0", 100.0), (100.0, 0.0)));
        // Bezier with a repeated point is two straight pieces.
        assert!(close(slider_end((0.0, 0.0), "B|100:0|100:0|100:100", 150.0), (100.0, 50.0)));
        // A curved bezier ends at its last control point when the length matches.
        let end = slider_end((0.0, 0.0), "B|50:100|100:0", 1e-3);
        assert!(close(end, (0.0, 0.0)));
        // Catmull passes through its points.
        assert!(close(slider_end((0.0, 0.0), "C|100:0", 100.0), (100.0, 0.0)));
        // Nothing usable: stays at the head.
        assert_eq!(slider_end((5.0, 6.0), "B", 100.0), (5.0, 6.0));
    }

    #[test]
    fn slider_end_position_and_time_in_a_map() {
        // 200 BPM (300 ms per beat), SliderMultiplier 2 -> 200 px per beat.
        let map = "[Difficulty]\nSliderMultiplier:2\n\n[TimingPoints]\n0,300,4,2,0,50,1,0\n4000,-50,4,2,0,50,0,0\n\n[HitObjects]\n\
            100,100,1000,2,0,L|300:100,1,200\n\
            100,100,2000,2,0,L|300:100,2,200\n\
            100,100,5000,2,0,L|300:100,1,200\n\
            256,192,6000,12,0,7000,0:0:0:0:\n\
            50,50,8000,1,0,0:0:0:0:\n";
        let o = parse(map).unwrap().objects;
        // One pass: ends at the far end, one beat later.
        assert_eq!((o[0].end_x, o[0].end_y, o[0].end_time), (300.0, 100.0, 1300.0));
        // Two passes: back at the head, two beats later.
        assert_eq!((o[1].end_x, o[1].end_y, o[1].end_time), (100.0, 100.0, 2600.0));
        // Under a 2x speed section the same slider takes half a beat.
        assert_eq!((o[2].end_x, o[2].end_time), (300.0, 5150.0));
        assert_eq!(o[3].end_time, 7000.0);
        assert_eq!((o[4].end_x, o[4].end_y, o[4].end_time), (50.0, 50.0, 8000.0));
    }

    #[test]
    fn missing_ar_falls_back_to_od() {
        let bm = parse("[Difficulty]\nCircleSize:5\nOverallDifficulty:6\n").unwrap();
        assert_eq!(bm.ar, 6.0);
    }
}
