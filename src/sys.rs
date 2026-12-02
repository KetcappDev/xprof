//! What Windows itself counts about the game while it runs (performance counters, any GPU vendor): how busy the
//! GPU is with the game, where the game's GPU memory lives (VRAM or spilled into system RAM), paging, and CPU.

use std::time::Instant;
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_HCOUNTER, PDH_HQUERY,
};

/// Key, label, unit of each value, in the order of [`Sys::sample`] (after the seconds).
pub const KEYS: [(&str, &str, &str); 8] = [
    ("gpu.use", "GPU busy with the game", "%"),
    ("cpu.use", "CPU used by the game (of the whole PC)", "%"),
    ("gpu.dedicated", "Game's GPU memory in VRAM", "MB"),
    ("gpu.shared", "Game's GPU memory spilled into system RAM", "MB"),
    ("vram.card", "VRAM used on the card (every program)", "MB"),
    ("ram.free", "RAM free", "MB"),
    ("page.ins", "Pages read from disk", "/s"),
    ("faults", "Page faults", "/s"),
];

/// Counter paths: the `(*)` ones are summed over the game's instances (named `pid_<pid>_…`) or over all.
const PATHS: [&str; 7] = [
    r"\GPU Engine(*)\Utilization Percentage",
    r"\GPU Process Memory(*)\Dedicated Usage",
    r"\GPU Process Memory(*)\Shared Usage",
    r"\GPU Adapter Memory(*)\Dedicated Usage",
    r"\Memory\Available MBytes",
    r"\Memory\Pages Input/sec",
    r"\Memory\Page Faults/sec",
];

pub struct Sys {
    pid: u32,
    query: PDH_HQUERY,
    counters: Vec<PDH_HCOUNTER>,
    cpu: Option<(Instant, u64)>,
    opened: Instant,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A PDH query with each of [`PATHS`] (a null counter where Windows lacks it: its value is NaN), collected once.
fn open() -> (PDH_HQUERY, Vec<PDH_HCOUNTER>) {
    let mut query = std::ptr::null_mut();
    let mut counters = Vec::new();
    // SAFETY: a PDH query the caller owns (closed on drop of `Sys`); paths are NUL-ended.
    unsafe {
        if PdhOpenQueryW(std::ptr::null(), 0, &mut query) == 0 {
            for p in PATHS {
                let mut c = std::ptr::null_mut();
                counters.push(if PdhAddEnglishCounterW(query, wide(p).as_ptr(), 0, &mut c) == 0 { c } else { std::ptr::null_mut() });
            }
            PdhCollectQueryData(query);
        }
    }
    (query, counters)
}

impl Sys {
    pub fn new(pid: u32) -> Self {
        let (query, counters) = open();
        let mut sys = Self { pid, query, counters, cpu: None, opened: Instant::now() };
        sys.cpu();
        sys
    }

    /// Every value of [`KEYS`] now (NaN where Windows has none). Rates are since the last call.
    pub fn sample(&mut self) -> [f64; 8] {
        // SAFETY: the query opened in `new`.
        unsafe { PdhCollectQueryData(self.query) };
        let game = format!("pid_{}_", self.pid);
        let items = |i: usize| -> Vec<(String, f64)> { self.items(self.counters.get(i).copied().unwrap_or(std::ptr::null_mut())) };
        let of_game = |i: usize| -> Vec<(String, f64)> { items(i).into_iter().filter(|(n, _)| n.starts_with(&game)).collect() };
        let sum = |v: Vec<(String, f64)>| if v.is_empty() { f64::NAN } else { v.iter().map(|x| x.1).sum() };
        // Task Manager's way: each engine type's engines added up, the busiest type.
        let mut by_type: std::collections::HashMap<String, f64> = Default::default();
        for (name, v) in of_game(0) {
            *by_type.entry(name.rsplit("engtype_").next().unwrap_or("").to_string()).or_default() += v;
        }
        let gpu = by_type.values().copied().reduce(f64::max).map_or(f64::NAN, |g| g.min(100.0));
        let mb = 1024.0 * 1024.0;
        let card = items(3).iter().map(|x| x.1).fold(f64::NAN, f64::max) / mb;
        let one = |i: usize| items(i).first().map_or(f64::NAN, |x| x.1);
        let v = [gpu, f64::NAN, sum(of_game(1)) / mb, sum(of_game(2)) / mb, card, one(4), one(5), one(6)];
        // A wildcard counter may keep the instances it had when it was made: until the game has GPU memory
        // (its device can come after it connected), the query is made again now and then.
        if v[2].is_nan() && self.opened.elapsed().as_secs() >= 5 {
            // SAFETY: the old query, replaced.
            unsafe { PdhCloseQuery(self.query) };
            (self.query, self.counters) = open();
            self.opened = Instant::now();
        }
        [v[0], self.cpu(), v[2], v[3], v[4], v[5], v[6], v[7]]
    }

    fn items(&self, counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        if counter.is_null() {
            return Vec::new();
        }
        // SAFETY: sized as PDH asks; item names point into the same buffer, read before it is dropped.
        unsafe {
            let (mut bytes, mut count) = (0u32, 0u32);
            PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, std::ptr::null_mut());
            if bytes == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, items) != 0 {
                return Vec::new();
            }
            (0..count as usize)
                .map(|i| &*items.add(i))
                .filter(|it| it.FmtValue.CStatus == 0)
                .map(|it| {
                    let mut len = 0;
                    while !it.szName.is_null() && *it.szName.add(len) != 0 {
                        len += 1;
                    }
                    let name = if it.szName.is_null() { String::new() } else { String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, len)) };
                    (name, it.FmtValue.Anonymous.doubleValue)
                })
                .collect()
        }
    }

    /// The game's CPU time since the last call, as a share of every logical processor.
    fn cpu(&mut self) -> f64 {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
        use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let ft = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        // SAFETY: a query-only handle, closed; the times are plain structures.
        let busy = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, self.pid);
            if h.is_null() {
                return f64::NAN;
            }
            let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let (mut a, mut b, mut k, mut u) = (z, z, z, z);
            let ok = GetProcessTimes(h, &mut a, &mut b, &mut k, &mut u) != 0;
            CloseHandle(h);
            if !ok {
                return f64::NAN;
            }
            ft(k) + ft(u)
        };
        let now = Instant::now();
        let out = match self.cpu {
            Some((then, before)) => {
                let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
                (busy.saturating_sub(before) as f64 / 1e7) / now.duration_since(then).as_secs_f64() / cores * 100.0
            }
            None => f64::NAN,
        };
        self.cpu = Some((now, busy));
        out
    }
}

impl Drop for Sys {
    fn drop(&mut self) {
        // SAFETY: the query opened in `new`.
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_this_pc() {
        let mut s = super::Sys::new(std::process::id());
        let mut spin = 0u64;
        let t = std::time::Instant::now();
        while t.elapsed().as_millis() < 300 {
            spin = spin.wrapping_add(1);
        }
        let v = s.sample();
        assert!(v[5] > 0.0, "free RAM {v:?}");
        assert!(v[1] > 0.0 && v[1] <= 100.0, "cpu {v:?} {spin}");
    }
}

#[cfg(test)]
mod pid_check {
    /// `XPROF_PID=<pid> cargo test -- --ignored gpu_of`: one second of that process's values.
    #[test]
    #[ignore]
    fn gpu_of() {
        let pid = std::env::var("XPROF_PID").unwrap().parse().unwrap();
        let mut s = super::Sys::new(pid);
        std::thread::sleep(std::time::Duration::from_secs(1));
        println!("{:?}", s.sample());
    }
}
