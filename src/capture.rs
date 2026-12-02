//! A captured frame (the layer's `capture` command, Diagnostics builds): every draw and dispatch in the order
//! recorded with what it runs and reads, and the other operations (copies, waits, dropped draws). Kept with the
//! run as `captures/frame-<n>.json`, with a screenshot `shots/capture-<n>.png` taken as it came.
//!
//! What it is for: a picture that is wrong in one place (a black texture, a grey material, a blocky area) is
//! made by some draw or dispatch. [`findings`] lists what the layer did not draw as the original hardware would: views
//! read through a stand-in (the grey texture for one not there yet, or a null view: black), dropped draws, and
//! wave64 programs that run approximately on 32-lane waves.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Default, Clone)]
pub struct Capture {
    #[serde(default)]
    pub frame: u64,
    #[serde(default)]
    pub ops: Vec<Op>,
    pub error: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
pub struct Op {
    #[serde(default)]
    pub list: String,
    pub text: Option<String>,
    pub draw: Option<Draw>,
}

#[derive(Deserialize, Default, Clone)]
pub struct Draw {
    #[serde(default)]
    pub kind: String,
    pub pipeline: Option<String>,
    pub state: Option<String>,
    #[serde(default)]
    pub targets: Vec<Texture>,
    pub depth: Option<Texture>,
    pub viewport: Option<[f64; 4]>,
    #[serde(default)]
    pub shaders: Vec<String>,
    #[serde(default)]
    pub reads: Vec<Read>,
}

#[derive(Deserialize, Default, Clone)]
pub struct Texture {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub w: u64,
    #[serde(default)]
    pub h: u64,
    #[serde(default)]
    pub format: u32,
}

impl Texture {
    pub fn text(&self) -> String {
        format!("{}x{} {}", self.w, self.h, format_name(self.format))
    }
}

/// A view a draw's shader reads: through a table (`Srv s1+4`) or picked from the heap (`u3 heap 812`).
#[derive(Deserialize, Default, Clone)]
pub struct Read {
    #[serde(default)]
    pub shader: String,
    #[serde(default)]
    pub slot: String,
    #[serde(default)]
    pub what: String,
    pub texture: Option<Texture>,
    pub stand_in: Option<String>,
}

/// The common DXGI formats by number (the rest as their number).
pub fn format_name(f: u32) -> String {
    let name = match f {
        0 => "UNKNOWN",
        2 => "R32G32B32A32_FLOAT",
        10 => "R16G16B16A16_FLOAT",
        11 => "R16G16B16A16_UNORM",
        16 => "R32G32_FLOAT",
        19 => "R32G8X24_TYPELESS (depth 32 + stencil)",
        20 => "D32_FLOAT_S8X24_UINT",
        27 => "R8G8B8A8_TYPELESS",
        39 => "R32_TYPELESS (depth 32)",
        44 => "R24G8_TYPELESS (depth 24 + stencil)",
        53 => "R16_TYPELESS (depth 16)",
        55 => "D16_UNORM",
        24 => "R10G10B10A2_UNORM",
        26 => "R11G11B10_FLOAT",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        34 => "R16G16_FLOAT",
        35 => "R16G16_UNORM",
        40 => "D32_FLOAT",
        41 => "R32_FLOAT",
        42 => "R32_UINT",
        45 => "D24_UNORM_S8_UINT",
        49 => "R8G8_UNORM",
        54 => "R16_FLOAT",
        56 => "R16_UNORM",
        57 => "R16_UINT",
        61 => "R8_UNORM",
        62 => "R8_UINT",
        65 => "A8_UNORM",
        71 => "BC1_UNORM",
        72 => "BC1_UNORM_SRGB",
        74 => "BC2_UNORM",
        77 => "BC3_UNORM",
        78 => "BC3_UNORM_SRGB",
        80 => "BC4_UNORM",
        83 => "BC5_UNORM",
        84 => "BC5_SNORM",
        87 => "B8G8R8A8_UNORM",
        91 => "B8G8R8A8_UNORM_SRGB",
        95 => "BC6H_UF16",
        96 => "BC6H_SF16",
        98 => "BC7_UNORM",
        99 => "BC7_UNORM_SRGB",
        _ => return format!("format {f}"),
    };
    name.to_string()
}

/// The run's captures (frame number, file), in frame order.
pub fn list(run: &Path) -> Vec<(u64, PathBuf)> {
    let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(run.join("captures"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| {
            let n = p.file_stem()?.to_str()?.strip_prefix("frame-")?.parse().ok()?;
            Some((n, p))
        })
        .collect();
    v.sort();
    v
}

pub fn load(path: &Path) -> Result<Capture, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// One kind of thing drawn otherwise than on the original hardware, with the operations (by index) it was found in.
pub struct Finding {
    pub what: String,
    /// Why it shows on screen, in a few words.
    pub looks: &'static str,
    pub ops: Vec<usize>,
    /// Shaders involved, with how often.
    pub shaders: BTreeMap<String, usize>,
}

impl Finding {
    /// In plain words, as it shows on screen first.
    pub fn title(&self) -> String {
        let w = self.what.as_str();
        if w.starts_with("reads a stand-in: grey") {
            "Grey: textures not loaded yet (a flat grey stand-in is shown)".into()
        } else if w.contains("until its texture's upload") {
            "Black: textures still uploading (an empty view is shown)".into()
        } else if w.contains("could not make this view") {
            "Black: textures the layer cannot show (a format, size or kind it does not support)".into()
        } else if let Some(r) = w.strip_prefix("dropped: left out on purpose: ") {
            format!("Missing on purpose: {r}")
        } else if let Some(r) = w.strip_prefix("dropped: ") {
            format!("Missing: {r}")
        } else if w.contains("wave64") {
            format!("Blocky or tiled: {}", w.replace("wave64 program", "wave64 programs that run").replace(" on 32-lane waves", " on this GPU"))
        } else {
            w.to_string()
        }
    }
}

/// What in `c` was not drawn as the original hardware would draw it, most draws first. `approximate`: the
/// wave64 programs the run's wave report found approximate or refused (by hash, with the verdict).
pub fn findings(c: &Capture, approximate: &BTreeMap<String, &'static str>) -> Vec<Finding> {
    let mut by: BTreeMap<String, Finding> = BTreeMap::new();
    let mut add = |what: String, looks: &'static str, i: usize, shader: &str| {
        let f = by.entry(what.clone()).or_insert_with(|| Finding { what, looks, ops: Vec::new(), shaders: BTreeMap::new() });
        if f.ops.last() != Some(&i) {
            f.ops.push(i);
        }
        if !shader.is_empty() {
            *f.shaders.entry(shader.to_string()).or_default() += 1;
        }
    };
    for (i, op) in c.ops.iter().enumerate() {
        if let Some(t) = &op.text
            && let Some(why) = t.strip_prefix("DROPPED ")
        {
            // (the reason names the shader where it is one)
            let shader = why.split_whitespace().find(|w| w.len() == 16 && w.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or("");
            add(format!("dropped: {}", why.split(" [").next().unwrap_or(why)), "missing: the draw did not run", i, shader);
        }
        let Some(d) = &op.draw else { continue };
        for r in &d.reads {
            if let Some(s) = &r.stand_in {
                let looks = if s.starts_with("grey") { "flat grey where its texture should be" } else { "black (zeros) where its texture should be" };
                add(format!("reads a stand-in: {s}"), looks, i, &r.shader);
            }
        }
        for s in &d.shaders {
            if let Some(v) = approximate.get(s) {
                add(
                    format!("wave64 program {v} on 32-lane waves"),
                    "blocky or tiled errors (often 8x8 tiles) in what it writes",
                    i,
                    s,
                );
            }
        }
    }
    let mut v: Vec<Finding> = by.into_values().collect();
    v.sort_by(|a, b| b.ops.len().cmp(&a.ops.len()));
    v
}

/// The passes of `c`: runs of consecutive draws into the same first target, as (first op, last op, target).
pub fn passes(c: &Capture) -> Vec<(usize, usize, String)> {
    let mut out: Vec<(usize, usize, String)> = Vec::new();
    for (i, op) in c.ops.iter().enumerate() {
        let Some(d) = &op.draw else { continue };
        let target = match (d.targets.first(), &d.depth) {
            (Some(t), _) => format!("{} {}", t.id, t.text()),
            (None, Some(z)) => format!("{} {} (depth only)", z.id, z.text()),
            (None, None) if d.kind.starts_with("dispatch") || d.kind.contains("kind") => "compute".to_string(),
            _ => "nothing".to_string(),
        };
        match out.last_mut() {
            Some(last) if last.2 == target => last.1 = i,
            _ => out.push((i, i, target)),
        }
    }
    out
}

/// A pixel's history over a captured frame (`capture_pixel`): after each draw and dispatch, the picked
/// pixel of each texture it wrote that lines up with the screen. Kept as `captures/frame-<n>-pixels.json`.
#[derive(Deserialize, Default, Clone)]
pub struct Pixels {
    #[serde(default)]
    pub frame: u64,
    #[serde(default)]
    pub u: f64,
    #[serde(default)]
    pub v: f64,
    /// More copies than the layer holds: the history stops early.
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub values: Vec<PixelValue>,
}

#[derive(Deserialize, Default, Clone)]
pub struct PixelValue {
    pub op: usize,
    #[serde(default)]
    pub texture: String,
    #[serde(default)]
    pub w: u64,
    #[serde(default)]
    pub h: u64,
    #[serde(default)]
    pub x: u32,
    #[serde(default)]
    pub y: u32,
    #[serde(default)]
    pub format: u32,
    /// The pixel's bytes in hex (16 of them; the format says how many count).
    #[serde(default)]
    pub bytes: String,
}

pub fn load_pixels(run: &Path, frame: u64) -> Option<Pixels> {
    serde_json::from_slice(&std::fs::read(run.join("captures").join(format!("frame-{frame}-pixels.json"))).ok()?).ok()
}

/// A 16-bit float.
fn half(h: u16) -> f32 {
    let (sign, exp, man) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
    let v = match exp {
        0 => man / 1024.0 * 2f32.powi(-14),
        31 => {
            if man == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -v } else { v }
}

/// A float of `man_bits` mantissa bits and 5 exponent bits, no sign (R11G11B10).
fn small_float(bits: u32, man_bits: u32) -> f32 {
    let exp = ((bits >> man_bits) & 0x1f) as i32;
    let man = (bits & ((1 << man_bits) - 1)) as f32 / (1u32 << man_bits) as f32;
    match exp {
        0 => man * 2f32.powi(-14),
        31 => f32::INFINITY,
        e => (1.0 + man) * 2f32.powi(e - 15),
    }
}

impl PixelValue {
    fn raw(&self) -> Vec<u8> {
        (0..self.bytes.len() / 2).filter_map(|i| u8::from_str_radix(&self.bytes[2 * i..2 * i + 2], 16).ok()).collect()
    }

    /// The pixel's channels as numbers (as many as its format has), if xprof knows the format. Typeless
    /// formats are read as the usual typed one (floats for 16 and 32 bits, unsigned normalized for 8 and 10).
    pub fn channels(&self) -> Option<Vec<f32>> {
        let b = self.raw();
        let u16_at = |i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
        if b.len() < 16 {
            return None;
        }
        Some(match self.format {
            1 | 2 => (0..4).map(|i| f32::from_bits(u32_at(i))).collect(),
            9 | 10 => (0..4).map(|i| half(u16_at(i))).collect(),
            11 => (0..4).map(|i| f32::from(u16_at(i)) / 65535.0).collect(),
            15 | 16 => (0..2).map(|i| f32::from_bits(u32_at(i))).collect(),
            23 | 24 => {
                let w = u32_at(0);
                vec![(w & 0x3ff) as f32 / 1023.0, ((w >> 10) & 0x3ff) as f32 / 1023.0, ((w >> 20) & 0x3ff) as f32 / 1023.0, (w >> 30) as f32 / 3.0]
            }
            26 => {
                let w = u32_at(0);
                vec![small_float(w & 0x7ff, 6), small_float((w >> 11) & 0x7ff, 6), small_float(w >> 22, 5)]
            }
            27..=29 => (0..4).map(|i| f32::from(b[i]) / 255.0).collect(),
            33 | 34 => (0..2).map(|i| half(u16_at(i))).collect(),
            35 => (0..2).map(|i| f32::from(u16_at(i)) / 65535.0).collect(),
            39 | 41 => vec![f32::from_bits(u32_at(0))],
            42 => vec![u32_at(0) as f32],
            48 | 49 => vec![f32::from(b[0]) / 255.0, f32::from(b[1]) / 255.0],
            53 | 54 => vec![half(u16_at(0))],
            56 => vec![f32::from(u16_at(0)) / 65535.0],
            60 | 61 | 65 => vec![f32::from(b[0]) / 255.0],
            87 | 90 | 91 => vec![f32::from(b[2]) / 255.0, f32::from(b[1]) / 255.0, f32::from(b[0]) / 255.0, f32::from(b[3]) / 255.0],
            _ => return None,
        })
    }

    /// The pixel as a colour to show: its first three channels (one channel: grey), clamped to 0..1.
    pub fn colour(&self) -> Option<[u8; 3]> {
        let c = self.channels()?;
        let at = |i: usize| (c.get(i).or(c.first()).copied().unwrap_or(0.0).clamp(0.0, 1.0) * 255.0) as u8;
        Some(if c.len() >= 3 { [at(0), at(1), at(2)] } else { [at(0); 3] })
    }

    /// In words: its channels, or its bytes where the format is not known.
    pub fn text(&self) -> String {
        match self.channels() {
            Some(c) => c.iter().map(|v| if v.is_finite() { format!("{v:.3}") } else { format!("{v}") }).collect::<Vec<_>>().join(", "),
            None => format!("{} bytes {}", format_name(self.format), &self.bytes[..self.bytes.len().min(16)]),
        }
    }
}

/// A step of a pixel's history: a value, and how it stands to the texture's value before it.
pub struct Step<'a> {
    pub value: &'a PixelValue,
    /// The texture's pixel was something else after the operation before (or this is its first value).
    pub changed: bool,
    /// Every channel is 0 now and was not before: the draw that made it black.
    pub went_black: bool,
}

/// `p`'s values in order, each compared with the same texture's value before it.
pub fn history(p: &Pixels) -> Vec<Step<'_>> {
    let mut last: std::collections::HashMap<&str, &PixelValue> = std::collections::HashMap::new();
    let zero = |v: &PixelValue| v.channels().is_some_and(|c| c.iter().take(3).all(|x| *x == 0.0));
    p.values
        .iter()
        .map(|v| {
            let before = last.insert(v.texture.as_str(), v);
            let changed = before.is_none_or(|b| b.bytes != v.bytes);
            let went_black = zero(v) && before.is_some_and(|b| !zero(b));
            Step { value: v, changed, went_black }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn pixel_values_read_and_their_history() {
        // R16G16B16A16_FLOAT 1.0, 0.5, 0, 1; then black; R11G11B10 1.0, 1.0, 1.0; B8G8R8A8 blue
        let one = "003c0038" .to_string() + "0000003c" + "0000000000000000";
        let p = super::Pixels {
            values: vec![
                super::PixelValue { op: 3, texture: "0xa".into(), format: 10, bytes: one, ..Default::default() },
                super::PixelValue { op: 9, texture: "0xa".into(), format: 10, bytes: "0".repeat(32), ..Default::default() },
                super::PixelValue { op: 12, texture: "0xb".into(), format: 26, bytes: format!("{:08x}", (15u32 << 6 | (15 << 6) << 11 | (15 << 5) << 22).swap_bytes()) + &"0".repeat(24), ..Default::default() },
                super::PixelValue { op: 14, texture: "0xc".into(), format: 87, bytes: "ff0000ff".to_string() + &"0".repeat(24), ..Default::default() },
            ],
            ..Default::default()
        };
        assert_eq!(p.values[0].channels().unwrap(), vec![1.0, 0.5, 0.0, 1.0]);
        assert_eq!(p.values[2].channels().unwrap(), vec![1.0, 1.0, 1.0]);
        assert_eq!(p.values[3].colour().unwrap(), [0, 0, 255]);
        let h = super::history(&p);
        assert!(h[0].changed && !h[0].went_black);
        assert!(h[1].changed && h[1].went_black);
    }

    #[test]
    fn finds_stand_ins_drops_and_approximate_waves() {
        let c: super::Capture = serde_json::from_str(
            r#"{"frame":9,"ops":[
            {"list":"0x1","draw":{"kind":"draw 3x1","pipeline":"p","shaders":["aaaa000000000001"],"targets":[{"id":"0x9","w":8,"h":8,"format":28}],
              "reads":[{"shader":"aaaa000000000001","slot":"Srv s1+0","what":"t","texture":null,"stand_in":"grey 1x1 stand-in: its texture is not there yet"}]}},
            {"list":"0x1","text":"DROPPED shader bbbb000000000002 failed to translate"},
            {"list":"0x2","draw":{"kind":"dispatch 8x8x1","pipeline":"c","shaders":["cccc000000000003"],"reads":[]}}]}"#,
        )
        .unwrap();
        let approx = std::collections::BTreeMap::from([("cccc000000000003".to_string(), "APPROXIMATE")]);
        let f = super::findings(&c, &approx);
        assert_eq!(f.len(), 3);
        assert!(f.iter().any(|f| f.what.starts_with("reads a stand-in: grey") && f.ops == [0] && f.shaders.contains_key("aaaa000000000001")));
        assert!(f.iter().any(|f| f.what.starts_with("dropped:") && f.shaders.contains_key("bbbb000000000002")));
        assert!(f.iter().any(|f| f.what.contains("APPROXIMATE") && f.ops == [2]));
        let p = super::passes(&c);
        assert_eq!(p[0].2, "0x9 8x8 R8G8B8A8_UNORM");
        assert_eq!(p[1].2, "compute");
    }
}
