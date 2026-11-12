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
                bm.objects.push(HitObject { x, y, time, kind });
            }
            _ => {}
        }
    }
    if bm.ar.is_nan() {
        // Old maps have no ApproachRate; osu! uses OD in that case.
        bm.ar = bm.od;
    }
    bm.objects.sort_by(|a, b| a.time.total_cmp(&b.time));

    // Dominant BPM: the beat length that is active for the longest time.
    timing.sort_by(|a, b| a.0.total_cmp(&b.0));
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
    fn missing_ar_falls_back_to_od() {
        let bm = parse("[Difficulty]\nCircleSize:5\nOverallDifficulty:6\n").unwrap();
        assert_eq!(bm.ar, 6.0);
    }
}
