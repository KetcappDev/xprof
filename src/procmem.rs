//! What xprof reads of the game process from outside: memory, thread names, and function names (dbghelp).

use std::collections::HashMap;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    IMAGEHLP_MODULEW64, SYMBOL_INFOW, SYMOPT_LOAD_LINES, SYMOPT_UNDNAME, SymCleanup, SymFromAddrW,
    SymGetModuleInfoW64, SymInitializeW, SymSetOptions,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetThreadDescription, OpenProcess, OpenThread, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_VM_READ, THREAD_QUERY_LIMITED_INFORMATION,
};

const MB: f64 = 1024.0 * 1024.0;

/// Private MB and working set MB of process `pid`.
pub fn process(pid: u32) -> Option<(f64, f64)> {
    // SAFETY: a query-only handle, closed; the counters structure is sized.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ok = K32GetProcessMemoryInfo(h, (&raw mut c).cast(), c.cb) != 0;
        CloseHandle(h);
        ok.then(|| (c.PrivateUsage as f64 / MB, c.WorkingSetSize as f64 / MB))
    }
}

/// MB of commit Windows can still hand out on this PC.
pub fn commit_left() -> Option<f64> {
    // SAFETY: a sized structure the call fills.
    unsafe {
        let mut p: PERFORMANCE_INFORMATION = std::mem::zeroed();
        p.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
        (K32GetPerformanceInfo(&mut p, p.cb) != 0)
            .then(|| (p.CommitLimit.saturating_sub(p.CommitTotal)) as f64 * p.PageSize as f64 / MB)
    }
}

/// Local time minus UTC, in seconds (for file names).
pub fn utc_offset_secs() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    // SAFETY: a sized structure the call fills.
    unsafe {
        let mut z: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let mode = GetTimeZoneInformation(&mut z);
        let dst = if mode == 2 { z.DaylightBias } else { 0 };
        -i64::from(z.Bias + dst) * 60
    }
}

/// Names of the game process's threads and code addresses, looked up once each.
pub struct Names {
    process: HANDLE,
    symbols: bool,
    code: HashMap<u64, String>,
    lines: HashMap<u64, Option<String>>,
    threads: HashMap<u32, String>,
    /// Bases of the modules given to dbghelp.
    loaded: std::collections::HashSet<u64>,
    /// Per module base without symbols: its functions (start, end), sorted, from its .pdata.
    functions: HashMap<u64, Vec<(u32, u32)>>,
    /// When the modules were last listed (heap objects never have a name: not again for each of them).
    listed: std::time::Instant,
}

impl Names {
    pub fn new(pid: u32) -> Self {
        // SAFETY: a handle of the game's process for dbghelp, closed on drop.
        let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        let symbols = !process.is_null()
            // SAFETY: dbghelp on that handle; the modules are loaded below, each at its place in the game.
            && unsafe {
                SymSetOptions(SYMOPT_UNDNAME | SYMOPT_LOAD_LINES);
                SymInitializeW(process, std::ptr::null(), 0) != 0
            };
        let mut names = Self { process, symbols, code: HashMap::new(), lines: HashMap::new(), threads: HashMap::new(), loaded: Default::default(), listed: std::time::Instant::now(), functions: HashMap::new() };
        names.load_modules();
        names
    }

    /// Every module of the game, loaded into dbghelp at its base (the symbol file found beside it or where its
    /// image says). Letting dbghelp find them itself left the layer's own without names.
    fn load_modules(&mut self) {
        use windows_sys::Win32::System::Diagnostics::Debug::{SymLoadModuleExW, SymSetSearchPathW};
        use windows_sys::Win32::System::ProcessStatus::{
            K32EnumProcessModulesEx, K32GetModuleFileNameExW, K32GetModuleInformation, LIST_MODULES_ALL, MODULEINFO,
        };
        if !self.symbols {
            return;
        }
        // SAFETY: arrays sized for the calls; module handles of the game's process, read only.
        unsafe {
            let mut modules = vec![std::ptr::null_mut(); 1024];
            let mut needed = 0u32;
            let bytes = (modules.len() * size_of::<HANDLE>()) as u32;
            if K32EnumProcessModulesEx(self.process, modules.as_mut_ptr(), bytes, &mut needed, LIST_MODULES_ALL) == 0 {
                return;
            }
            for &m in &modules[..(needed as usize / size_of::<HANDLE>()).min(modules.len())] {
                let mut info: MODULEINFO = std::mem::zeroed();
                if K32GetModuleInformation(self.process, m, &mut info, size_of::<MODULEINFO>() as u32) == 0 {
                    continue;
                }
                let base = info.lpBaseOfDll as u64;
                if !self.loaded.insert(base) {
                    continue;
                }
                let mut path = [0u16; 1024];
                let len = K32GetModuleFileNameExW(self.process, m, path.as_mut_ptr(), path.len() as u32) as usize;
                path[len.min(path.len() - 1)] = 0;
                // A symbol file named without a folder in the image (engine.pdb) is only looked for on the search
                // path: make that the module's own folder.
                let mut dir: Vec<u16> = path[..path.iter().rposition(|&c| c == b'\\' as u16).unwrap_or(0)].to_vec();
                dir.push(0);
                SymSetSearchPathW(self.process, dir.as_ptr());
                SymLoadModuleExW(self.process, std::ptr::null_mut(), path.as_ptr(), std::ptr::null(), base, info.SizeOfImage, std::ptr::null(), 0);
            }
        }
    }

    /// The function at `addr`, or its module and 4 KB page where there are no symbols (the game's own code).
    pub fn code(&mut self, addr: u64) -> String {
        if let Some(n) = self.code.get(&addr) {
            return n.clone();
        }
        let mut name = self.look_up(addr);
        if name.starts_with("0x") && self.listed.elapsed() > std::time::Duration::from_secs(2) {
            // A module loaded since (the game loads some late): look once more.
            self.listed = std::time::Instant::now();
            self.load_modules();
            name = self.look_up(addr);
        }
        let name = without_generics(&name);
        self.code.insert(addr, name.clone());
        name
    }

    /// The source line of `addr` (`file.rs:123`, the file's name alone), where the symbols have lines.
    pub fn line(&mut self, addr: u64) -> Option<String> {
        use windows_sys::Win32::System::Diagnostics::Debug::{IMAGEHLP_LINEW64, SymGetLineFromAddrW64};
        if !self.symbols {
            return None;
        }
        if let Some(l) = self.lines.get(&addr) {
            return l.clone();
        }
        // SAFETY: a sized structure the call fills; the file name it points to lives in dbghelp's session.
        let line = unsafe {
            let mut l: IMAGEHLP_LINEW64 = std::mem::zeroed();
            l.SizeOfStruct = size_of::<IMAGEHLP_LINEW64>() as u32;
            let mut displacement = 0u32;
            (SymGetLineFromAddrW64(self.process, addr, &mut displacement, &mut l) != 0 && !l.FileName.is_null()).then(|| {
                let len = (0..).take_while(|&i| *l.FileName.add(i) != 0).count();
                let path = String::from_utf16_lossy(std::slice::from_raw_parts(l.FileName, len));
                let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
                format!("{file}:{}", l.LineNumber)
            })
        };
        self.lines.insert(addr, line.clone());
        line
    }

    fn look_up(&mut self, addr: u64) -> String {
        if !self.symbols {
            return format!("0x{addr:x}");
        }
        // SAFETY: a SYMBOL_INFOW with room for its name after it, and a sized module structure.
        unsafe {
            const MAX: usize = 512;
            let mut buf = vec![0u64; (size_of::<SYMBOL_INFOW>() + MAX * 2).div_ceil(8)];
            let info = buf.as_mut_ptr().cast::<SYMBOL_INFOW>();
            (*info).SizeOfStruct = size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = MAX as u32;
            let mut displacement = 0u64;
            // First: it loads the module's symbols (they are deferred until asked).
            let found = SymFromAddrW(self.process, addr, &mut displacement, info) != 0;
            let mut module: IMAGEHLP_MODULEW64 = std::mem::zeroed();
            module.SizeOfStruct = size_of::<IMAGEHLP_MODULEW64>() as u32;
            let module_name = (SymGetModuleInfoW64(self.process, addr, &mut module) != 0).then(|| {
                let n = &module.ModuleName;
                String::from_utf16_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())])
            });
            // Exported names only (SymExport, 4) say little: such a module is named by page instead.
            if found && module.SymType != 4 {
                let len = (*info).NameLen as usize;
                let name = std::slice::from_raw_parts((&raw const (*info).Name).cast::<u16>(), len);
                return rust_name(&String::from_utf16_lossy(name));
            }
            let base = module.BaseOfImage;
            match module_name {
                // No names (the game's own code): its function, from the image's own table of functions (.pdata,
                // which every x64 image has for unwinding); the 4 KB page where an address is in none.
                Some(m) => match self.function_of(base, addr) {
                    Some(start) => format!("{m}+0x{start:x} (function)"),
                    None => format!("{m}+0x{:x}", (addr - base) & !0xfff),
                },
                None => format!("0x{addr:x}"),
            }
        }
    }

    /// The start (offset in the image) of the function at `addr` in the image at `base`.
    fn function_of(&mut self, base: u64, addr: u64) -> Option<u32> {
        let process = self.process;
        let table = self.functions.entry(base).or_insert_with(|| functions(process, base));
        let rva = u32::try_from(addr.checked_sub(base)?).ok()?;
        let i = table.partition_point(|f| f.0 <= rva);
        let (start, end) = *table.get(i.checked_sub(1)?)?;
        (rva < end).then_some(start)
    }

    pub fn thread(&mut self, tid: u32) -> String {
        if let Some(n) = self.threads.get(&tid) {
            return n.clone();
        }
        // SAFETY: a query-only handle, closed; the description is freed with LocalFree.
        let name = unsafe {
            let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid);
            let mut text: *mut u16 = std::ptr::null_mut();
            let mut name = String::new();
            if !h.is_null() {
                if GetThreadDescription(h, &mut text) >= 0 && !text.is_null() {
                    let len = (0..).take_while(|&i| *text.add(i) != 0).count();
                    name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                    LocalFree(text.cast());
                }
                CloseHandle(h);
            }
            name
        };
        let name = if name.is_empty() { format!("thread {tid}") } else { name };
        self.threads.insert(tid, name.clone());
        name
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        if !self.process.is_null() {
            // SAFETY: our handle and dbghelp session.
            unsafe {
                if self.symbols {
                    SymCleanup(self.process);
                }
                CloseHandle(self.process);
            }
        }
    }
}

/// The functions of the image at `base` in `process`: (start, end) offsets, sorted, from its exception directory
/// (`.pdata`, one entry of 12 bytes a function). Empty when the headers cannot be read.
///
/// ponytail: a function split into chained parts (`UNW_FLAG_CHAININFO`) counts as several; following each part's
/// unwind data to its first would join them.
fn functions(process: HANDLE, base: u64) -> Vec<(u32, u32)> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    let read = |at: u64, len: usize| -> Option<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let mut got = 0usize;
        // SAFETY: reads into our own buffer of that size.
        let ok = unsafe { ReadProcessMemory(process, at as *const _, buf.as_mut_ptr().cast(), len, &mut got) } != 0;
        (ok && got == len).then_some(buf)
    };
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let Some(head) = read(base, 0x1000) else { return Vec::new() };
    let nt = u32_at(&head, 0x3c) as usize;
    // "PE\0\0", then a 64-bit optional header (magic 0x20b) whose data directory 3 is the exception table.
    if nt + 24 + 144 > head.len() || &head[nt..nt + 4] != b"PE\0\0" || head[nt + 24..nt + 26] != [0x0b, 0x02] {
        return Vec::new();
    }
    let dir = nt + 24 + 112 + 3 * 8;
    let (va, size) = (u32_at(&head, dir), u32_at(&head, dir + 4) as usize);
    let Some(table) = (va != 0 && size >= 12).then(|| read(base + u64::from(va), size)).flatten() else { return Vec::new() };
    let mut out: Vec<(u32, u32)> = table.chunks_exact(12).map(|e| (u32_at(e, 0), u32_at(e, 4))).filter(|f| f.0 < f.1).collect();
    out.sort_unstable();
    out
}

/// A Rust symbol in its compressed (v0) form, `_RNvNtCs73a1h_6render4host10LINE_MOVED.llvm.38…`, as the
/// path it names: `render::host::LINE_MOVED`. Other names come back as they are.
fn rust_name(s: &str) -> String {
    let s = s.split(".llvm.").next().unwrap_or(s);
    let Some(body) = s.strip_prefix("_R").or_else(|| s.strip_prefix('R')).filter(|b| b.starts_with('N')) else {
        return s.to_string();
    };
    // The crate's disambiguator (`Cs<base62>_`) holds digits that are no lengths.
    let mut rest = body.to_string();
    while let Some(at) = rest.find("Cs") {
        match rest[at..].find('_') {
            Some(end) => rest.replace_range(at..at + end + 1, "C"),
            None => break,
        }
    }
    let b = rest.as_bytes();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let n: usize = rest[start..i].parse().unwrap_or(0);
            // `_` may separate a length from an identifier that begins with a digit or `_`.
            if b.get(i) == Some(&b'_') {
                i += 1;
            }
            if n > 0 && i + n <= b.len() {
                parts.push(&rest[i..i + n]);
                i += n;
                continue;
            }
        }
        i += 1;
    }
    if parts.is_empty() { s.to_string() } else { parts.join("::") }
}

/// `a::f<alloc::…, …>` as `a::f`: generic arguments after a name, which make one function many long rows. A
/// leading `<impl X as Y>` stays.
fn without_generics(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut depth = 0;
    for c in name.chars() {
        match c {
            '<' if depth > 0 || out.ends_with(|p: char| p.is_alphanumeric() || p == '_' || p == '$') => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn generics_go() {
        assert_eq!(
            super::without_generics("alloc::btree::NodeRef<alloc::Mut, tuple$<bool, array$<u32,14> > >::search_tree<u32>"),
            "alloc::btree::NodeRef::search_tree"
        );
        assert_eq!(super::without_generics("render::queue::behind::Lane::serve<enum2$<Job> >"), "render::queue::behind::Lane::serve");
        assert_eq!(super::without_generics("<impl Foo as Bar>::go"), "<impl Foo as Bar>::go");
        assert_eq!(super::without_generics("game-image+0x10 (function)"), "game-image+0x10 (function)");
    }

    #[test]
    fn reads_the_function_table_of_an_image() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let base = reads_the_function_table_of_an_image as *const () as usize as u64;
        // Our own image: the module whose range holds this function.
        let mut names = super::Names::new(std::process::id());
        assert!(!names.code(base).is_empty());
        let module = names.loaded.iter().copied().filter(|&b| b <= base).max().unwrap();
        // SAFETY: a pseudo-handle of this process.
        let table = super::functions(unsafe { GetCurrentProcess() }, module);
        assert!(table.len() > 100, "{} functions", table.len());
        let rva = (base - module) as u32;
        assert!(table.iter().any(|f| f.0 <= rva && rva < f.1), "this function is in the table");
        assert!(table.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[test]
    fn rust_names() {
        assert_eq!(super::rust_name("RNvNtCs73a1hNVN9Ii_6render4host10LINE_MOVED.llvm.3891785417592939868"), "render::host::LINE_MOVED");
        assert_eq!(super::rust_name("_RNvNtNtCs73a1hNVN9Ii_6render5queue6behind6QUEUED"), "render::queue::behind::QUEUED");
        assert_eq!(super::rust_name("audio::mixer::Voice::enable"), "audio::mixer::Voice::enable");
    }

    #[test]
    fn reads_this_process() {
        assert!(super::commit_left().unwrap() > 0.0);
        let (private, ws) = super::process(std::process::id()).unwrap();
        assert!(private > 0.0 && ws > 0.0);
        let mut n = super::Names::new(std::process::id());
        let here = reads_this_process as *const () as usize as u64;
        // With symbols the function name, without (a release test binary) the module and page.
        let name = n.code(here);
        // (A release test build's public symbols can name a neighbour this one was folded into.)
        assert!(!name.is_empty());
        // A line, where the symbols carry lines (not a release build's public names), is this file's.
        if let Some(l) = n.line(here) {
            assert!(l.starts_with("procmem.rs:"), "{l}");
        }
    }
}
