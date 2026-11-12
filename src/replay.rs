//! `.osr` replay reader (and a writer, used for tests and fixtures).
//!
//! Layout: a fixed header, then the cursor frames as an LZMA-compressed
//! string of `delta_ms|x|y|keys,` entries.

use anyhow::{anyhow, bail, Context, Result};
use std::io::Cursor;

/// Ticks (100 ns) between 0001-01-01 and 1970-01-01.
const TICKS_TO_UNIX: i64 = 621_355_968_000_000_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Absolute time in map milliseconds.
    pub time: i64,
    pub x: f32,
    pub y: f32,
    /// Bitmask: M1=1, M2=2, K1=4, K2=8, Smoke=16.
    pub keys: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replay {
    pub mode: u8,
    pub version: i32,
    pub beatmap_md5: String,
    pub player: String,
    pub replay_md5: String,
    pub n300: u16,
    pub n100: u16,
    pub n50: u16,
    pub ngeki: u16,
    pub nkatu: u16,
    pub nmiss: u16,
    pub score: i32,
    pub max_combo: u16,
    pub perfect: bool,
    pub mods: u32,
    /// When the play was set, in Unix seconds.
    pub timestamp: i64,
    pub frames: Vec<Frame>,
}

impl Replay {
    /// osu!lazer writes versions of 30000000 and above.
    pub fn is_lazer(&self) -> bool {
        self.version >= 30_000_000
    }
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len());
        let end = end.ok_or_else(|| anyhow!("unexpected end of replay file"))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<String> {
        match self.u8()? {
            0x00 => Ok(String::new()),
            0x0b => {
                let mut len = 0usize;
                let mut shift = 0;
                loop {
                    let b = self.u8()?;
                    len |= ((b & 0x7f) as usize) << shift;
                    if b & 0x80 == 0 {
                        break;
                    }
                    shift += 7;
                    if shift > 35 {
                        bail!("bad string length");
                    }
                }
                Ok(String::from_utf8_lossy(self.take(len)?).into_owned())
            }
            other => bail!("bad string marker {other:#x}"),
        }
    }
}

pub fn parse(bytes: &[u8]) -> Result<Replay> {
    let mut r = Reader { b: bytes, pos: 0 };
    let mut rp = Replay {
        mode: r.u8()?,
        version: r.i32()?,
        beatmap_md5: r.string()?,
        player: r.string()?,
        replay_md5: r.string()?,
        n300: r.u16()?,
        n100: r.u16()?,
        n50: r.u16()?,
        ngeki: r.u16()?,
        nkatu: r.u16()?,
        nmiss: r.u16()?,
        score: r.i32()?,
        max_combo: r.u16()?,
        perfect: r.u8()? != 0,
        mods: r.i32()? as u32,
        ..Default::default()
    };
    let _life_bar = r.string()?;
    rp.timestamp = (r.i64()? - TICKS_TO_UNIX).div_euclid(10_000_000);
    let len = r.i32()?;
    if len < 0 {
        bail!("negative replay data length");
    }
    let data = r.take(len as usize)?;
    // Anything after this (online score id, lazer score info) is not needed.

    if !data.is_empty() {
        let mut out = Vec::new();
        lzma_rs::lzma_decompress(&mut Cursor::new(data), &mut out)
            .map_err(|e| anyhow!("LZMA error: {e:?}"))
            .context("decompressing replay frames")?;
        let text = String::from_utf8_lossy(&out);
        let mut time = 0i64;
        for part in text.split(',') {
            let f: Vec<&str> = part.split('|').collect();
            if f.len() != 4 {
                continue;
            }
            let (Ok(w), Ok(x), Ok(y), Ok(z)) = (
                f[0].parse::<f64>(),
                f[1].parse::<f32>(),
                f[2].parse::<f32>(),
                f[3].parse::<f64>(),
            ) else {
                continue;
            };
            if w as i64 == -12345 {
                continue; // RNG seed entry, not a cursor frame
            }
            time += w as i64;
            rp.frames.push(Frame { time, x, y, keys: z as u32 });
        }
    }
    Ok(rp)
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.push(0);
        return;
    }
    out.push(0x0b);
    let mut len = s.len();
    loop {
        let b = (len & 0x7f) as u8;
        len >>= 7;
        if len == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
    out.extend_from_slice(s.as_bytes());
}

/// Serialize a replay to `.osr` bytes. Frames must be in time order.
pub fn encode(rp: &Replay) -> Result<Vec<u8>> {
    let mut out = vec![rp.mode];
    out.extend_from_slice(&rp.version.to_le_bytes());
    put_string(&mut out, &rp.beatmap_md5);
    put_string(&mut out, &rp.player);
    put_string(&mut out, &rp.replay_md5);
    for v in [rp.n300, rp.n100, rp.n50, rp.ngeki, rp.nkatu, rp.nmiss] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&rp.score.to_le_bytes());
    out.extend_from_slice(&rp.max_combo.to_le_bytes());
    out.push(rp.perfect as u8);
    out.extend_from_slice(&(rp.mods as i32).to_le_bytes());
    put_string(&mut out, "");
    out.extend_from_slice(&(rp.timestamp * 10_000_000 + TICKS_TO_UNIX).to_le_bytes());

    let mut text = String::new();
    let mut prev = 0i64;
    for f in &rp.frames {
        text.push_str(&format!("{}|{}|{}|{},", f.time - prev, f.x, f.y, f.keys));
        prev = f.time;
    }
    text.push_str("-12345|0|0|0,");
    let mut data = Vec::new();
    lzma_rs::lzma_compress(&mut Cursor::new(text.as_bytes()), &mut data)?;
    out.extend_from_slice(&(data.len() as i32).to_le_bytes());
    out.extend_from_slice(&data);
    out.extend_from_slice(&0i64.to_le_bytes()); // online score id
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let rp = Replay {
            mode: 0,
            version: 20_230_101,
            beatmap_md5: "0123456789abcdef0123456789abcdef".into(),
            player: "tester".into(),
            replay_md5: "fedcba9876543210fedcba9876543210".into(),
            n300: 10,
            n100: 2,
            n50: 1,
            nmiss: 3,
            score: 123_456,
            max_combo: 42,
            mods: 16 | 64,
            timestamp: 1_700_000_000,
            frames: vec![
                Frame { time: 0, x: 256.0, y: -500.0, keys: 0 },
                Frame { time: 980, x: 100.5, y: 100.25, keys: 0 },
                Frame { time: 1000, x: 100.0, y: 100.0, keys: 5 },
                Frame { time: 1020, x: 100.0, y: 100.0, keys: 0 },
            ],
            ..Default::default()
        };
        let back = parse(&encode(&rp).unwrap()).unwrap();
        assert_eq!(back, rp);
    }

    #[test]
    fn truncated_file_is_an_error() {
        assert!(parse(&[0, 1, 2]).is_err());
    }
}
