//! Screenshots of the game kept with a run (`<run>/shots/<label>.png`), and two of them compared: shots with the
//! same label in two runs (taken at the same moment of a scripted run) show what a switch changed in the picture.

use std::path::{Path, PathBuf};

/// Width, height, RGB bytes.
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
}

/// The game's largest window that is not minimized, as it shows now.
pub fn capture(pid: u32) -> Result<Image, String> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClientRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible};
    struct Find {
        pid: u32,
        best: (i64, HWND),
    }
    unsafe extern "system" fn each(w: HWND, l: LPARAM) -> i32 {
        // SAFETY: `l` is the `Find` handed to EnumWindows below, alive for the call.
        unsafe {
            let f = &mut *(l as *mut Find);
            let mut pid = 0;
            GetWindowThreadProcessId(w, &mut pid);
            let mut r: RECT = std::mem::zeroed();
            if pid == f.pid && IsWindowVisible(w) != 0 && IsIconic(w) == 0 && GetClientRect(w, &mut r) != 0 {
                let area = i64::from(r.right) * i64::from(r.bottom);
                if area > f.best.0 {
                    f.best = (area, w);
                }
            }
        }
        1
    }
    // SAFETY: window and GDI calls on handles made here and released before returning; buffers sized for them.
    unsafe {
        let mut f = Find { pid, best: (0, std::ptr::null_mut()) };
        EnumWindows(Some(each), &raw mut f as LPARAM);
        let w = f.best.1;
        if w.is_null() {
            return Err(format!("process {pid} has no visible window (minimized?)"));
        }
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(w, &mut r);
        let mut at = POINT { x: 0, y: 0 };
        ClientToScreen(w, &mut at);
        let (cw, ch) = (r.right, r.bottom);
        if cw <= 0 || ch <= 0 {
            return Err("the game's window has no size".into());
        }
        // The window drawn by itself first (right even with other windows over it, xprof's included), else the
        // screen where it is.
        let grab = |print: bool| -> Option<Vec<u8>> {
            let screen = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, cw, ch);
            let old = SelectObject(mem, bmp);
            let copied = if print {
                use windows_sys::Win32::Storage::Xps::{PW_CLIENTONLY, PrintWindow};
                PrintWindow(w, mem, PW_CLIENTONLY | windows_sys::Win32::UI::WindowsAndMessaging::PW_RENDERFULLCONTENT) != 0
            } else {
                BitBlt(mem, 0, 0, cw, ch, screen, at.x, at.y, SRCCOPY) != 0
            };
            SelectObject(mem, old);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cw,
                biHeight: -ch,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bgra = vec![0u8; (cw * ch * 4) as usize];
            let rows = GetDIBits(mem, bmp, 0, ch as u32, bgra.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            // An all-black picture is what PrintWindow gives for a window it cannot draw.
            (copied && rows != 0 && (!print || bgra.chunks_exact(4).any(|p| p[0] | p[1] | p[2] != 0))).then_some(bgra)
        };
        let bgra = grab(true).or_else(|| grab(false)).ok_or("the game's window could not be copied")?;
        let rgb = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        Ok(Image { w: cw as u32, h: ch as u32, rgb })
    }
}

/// A label as a file name: letters, digits, `-`, `_` and `.`.
pub fn clean(label: &str) -> String {
    let s: String = label.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    if s.is_empty() { "shot".into() } else { s }
}

/// Takes a shot of process `pid` into `run`'s shots folder; its path.
pub fn take(run: &Path, pid: u32, label: &str) -> Result<PathBuf, String> {
    let img = capture(pid)?;
    let dir = run.join("shots");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{}.png", clean(label)));
    save(&path, &img)?;
    Ok(path)
}

pub fn save(path: &Path, img: &Image) -> Result<(), String> {
    let f = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut enc = png::Encoder::new(f, img.w, img.h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut w| w.write_image_data(&img.rgb)).map_err(|e| e.to_string())
}

pub fn load(path: &Path) -> Result<Image, String> {
    let f = std::io::BufReader::new(std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut dec = png::Decoder::new(f);
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("too large")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let n = info.color_type.samples();
    let rgb = buf[..info.buffer_size()].chunks_exact(n).flat_map(|p| if n >= 3 { [p[0], p[1], p[2]] } else { [p[0]; 3] }).collect();
    Ok(Image { w: info.width, h: info.height, rgb })
}

/// The run's shots by label, sorted.
pub fn list(run: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(run.join("shots"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .map(|p| (p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), p))
        .collect();
    v.sort();
    v
}

/// Average brightness (0-255) and the share of near-white pixels (%): catches white or black screens.
pub fn brightness(img: &Image) -> (f64, f64) {
    let n = (img.rgb.len() / 3).max(1) as f64;
    let (mut sum, mut white) = (0u64, 0u64);
    for p in img.rgb.chunks_exact(3) {
        let l = (u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000;
        sum += u64::from(l);
        white += u64::from(l > 240);
    }
    (sum as f64 / n, white as f64 * 100.0 / n)
}

pub struct Diff {
    /// Mean of each pixel's largest channel difference (0-255).
    pub mean: f64,
    /// Pixels that differ by more than a little (%).
    pub changed_pct: f64,
    /// `a` darkened, with the differing pixels in red (brighter: more different).
    pub image: Image,
}

/// Pixels differing by more than this count as changed (below it: dithering, noise, temporal AA).
const CHANGED: u8 = 24;

pub fn diff(a: &Image, b: &Image) -> Option<Diff> {
    if (a.w, a.h) != (b.w, b.h) {
        return None;
    }
    let (mut sum, mut changed) = (0u64, 0u64);
    let mut out = Vec::with_capacity(a.rgb.len());
    for (p, q) in a.rgb.chunks_exact(3).zip(b.rgb.chunks_exact(3)) {
        let d = (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap_or(0);
        sum += u64::from(d);
        let grey = ((u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 9) as u8;
        if d > CHANGED {
            changed += 1;
            out.extend([255, grey / 2, grey / 2]);
        } else {
            out.extend([grey; 3]);
        }
    }
    let n = (a.rgb.len() / 3).max(1) as f64;
    Some(Diff { mean: sum as f64 / n, changed_pct: changed as f64 * 100.0 / n, image: Image { w: a.w, h: a.h, rgb: out } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_loads_and_compares() {
        let dir = std::env::temp_dir().join(format!("xprof-shots-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("shots")).unwrap();
        let a = Image { w: 4, h: 2, rgb: vec![100; 24] };
        let mut b = Image { w: 4, h: 2, rgb: vec![100; 24] };
        b.rgb[0] = 250;
        save(&dir.join("shots").join("at-60s.png"), &a).unwrap();
        let back = load(&dir.join("shots").join("at-60s.png")).unwrap();
        assert_eq!((back.w, back.h, &back.rgb), (4, 2, &a.rgb));
        assert_eq!(list(&dir)[0].0, "at-60s");
        let d = diff(&a, &b).unwrap();
        assert_eq!(d.changed_pct, 12.5);
        assert_eq!(d.image.rgb[0], 255);
        assert_eq!(brightness(&a).0, 100.0);
        assert_eq!(clean("at 60s/x"), "at-60s-x");
        std::fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod pid_check {
    /// `XPROF_PID=<pid> XPROF_SHOT=<out.png> cargo test -- --ignored shot_of`: a shot of that process's window.
    #[test]
    #[ignore]
    fn shot_of() {
        let img = super::capture(std::env::var("XPROF_PID").unwrap().parse().unwrap()).unwrap();
        super::save(std::path::Path::new(&std::env::var("XPROF_SHOT").unwrap()), &img).unwrap();
    }
}
