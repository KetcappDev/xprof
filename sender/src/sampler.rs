//! The sampler: a thread above everyone else's priority that, many times a second, stops each sampled thread
//! for a moment and notes where it is: its instruction pointer and the words on top of its stack that point
//! into loaded code (scanned, not unwound: a stale return address can show among them; xprof names each and
//! takes the first that tells something).
//!
//! While a thread is stopped the sampler only calls the kernel (its registers, a copy of its stack into a
//! buffer made beforehand): it allocates and locks nothing a stopped thread may hold. Everything else is done
//! after it runs again.
//!
//! Sampled: the threads that asked ([`register`]), and the busiest others by CPU time over the last second.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext, ReadProcessMemory};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows_sys::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, GetThreadTimes, OpenThread, ResumeThread, SetThreadPriority, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_PRIORITY_TIME_CRITICAL, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// Threads always sampled.
static REGISTERED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Threads never sampled (this crate's own).
static EXCLUDED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Stack words copied per sample, and return addresses kept.
const STACK_WORDS: usize = 128;
const DEPTH: usize = 16;

pub(crate) fn register(tid: u32) {
    let mut r = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    if !r.contains(&tid) {
        r.push(tid);
    }
}

/// The calling thread is never sampled.
pub(crate) fn exclude_this_thread() {
    // SAFETY: plain query.
    let tid = unsafe { GetCurrentThreadId() };
    EXCLUDED.lock().unwrap_or_else(|e| e.into_inner()).push(tid);
}

pub(crate) fn start(hz: u32, busiest: usize) {
    std::thread::Builder::new().name("xprof-sampler".into()).spawn(move || run(hz, busiest)).ok();
}

struct Thread {
    handle: HANDLE,
    cpu: u64,
    busy: u64,
}

fn run(hz: u32, busiest: usize) {
    exclude_this_thread();
    // Above the game's threads, or it starves exactly when frames are slow and the samples are wanted.
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    let period = Duration::from_secs_f64(1.0 / f64::from(hz.max(1)));
    let mut threads: HashMap<u32, Thread> = HashMap::new();
    let mut sampled: Vec<(u32, HANDLE)> = Vec::new();
    let mut modules: Vec<(u64, u64)> = Vec::new();
    let mut looked = Instant::now() - Duration::from_secs(10);
    let mut words = [0u64; STACK_WORDS];
    while crate::spans_on() {
        if looked.elapsed() >= Duration::from_secs(1) {
            looked = Instant::now();
            refresh(&mut threads);
            modules = code_ranges();
            let registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut by_busy: Vec<(&u32, &Thread)> = threads.iter().filter(|(t, _)| !registered.contains(t)).collect();
            by_busy.sort_by(|a, b| b.1.busy.cmp(&a.1.busy));
            sampled = by_busy.iter().take(busiest).filter(|(_, t)| t.busy > 0).map(|(tid, t)| (**tid, t.handle)).collect();
            sampled.extend(registered.iter().filter_map(|tid| threads.get(tid).map(|t| (*tid, t.handle))));
        }
        let started = Instant::now();
        for &(tid, handle) in &sampled {
            let Some(rip) = sample(handle, &mut words) else { continue };
            let in_code = |w: u64| modules.iter().any(|&(a, b)| w >= a && w < b);
            let stack: Box<[u64]> = words.iter().copied().filter(|&w| in_code(w)).take(DEPTH).collect();
            crate::push(crate::Kind::Sample, crate::now_us(), 0, std::borrow::Cow::Borrowed(""), rip, 0, Some(stack), tid);
        }
        std::thread::sleep(period.saturating_sub(started.elapsed()));
    }
    for t in threads.values() {
        // SAFETY: handles this thread opened.
        unsafe { CloseHandle(t.handle) };
    }
}

/// Stops the thread, notes its instruction pointer and copies the top of its stack into `words`, lets it
/// run again. Nothing in between allocates or takes a lock.
fn sample(handle: HANDLE, words: &mut [u64; STACK_WORDS]) -> Option<u64> {
    // SAFETY: a thread handle opened with the rights used; the context is aligned and sized by its type; the
    // stack is read through ReadProcessMemory, which fails on memory that is not there instead of faulting.
    unsafe {
        if SuspendThread(handle) == u32::MAX {
            return None;
        }
        let mut ctx: CONTEXT = std::mem::zeroed();
        ctx.ContextFlags = CONTEXT_CONTROL_AMD64;
        let got = GetThreadContext(handle, &mut ctx) != 0;
        let mut read = 0usize;
        if got {
            words.fill(0);
            ReadProcessMemory(
                GetCurrentProcess(),
                ctx.Rsp as *const _,
                words.as_mut_ptr().cast(),
                size_of_val(words),
                &mut read,
            );
        }
        ResumeThread(handle);
        got.then_some(ctx.Rip)
    }
}

/// The process's threads now, each with its CPU time over the last second; new ones opened, gone ones closed.
fn refresh(threads: &mut HashMap<u32, Thread>) {
    let excluded = EXCLUDED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut alive = Vec::new();
    // SAFETY: a snapshot this function closes; the entry is sized as the call asks.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return;
        }
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = size_of::<THREADENTRY32>() as u32;
        let me = std::process::id();
        let mut more = Thread32First(snap, &mut e) != 0;
        while more {
            if e.th32OwnerProcessID == me && !excluded.contains(&e.th32ThreadID) {
                alive.push(e.th32ThreadID);
            }
            more = Thread32Next(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    threads.retain(|tid, t| {
        let keep = alive.contains(tid);
        if !keep {
            // SAFETY: a handle this module opened.
            unsafe { CloseHandle(t.handle) };
        }
        keep
    });
    for tid in alive {
        let t = threads.entry(tid).or_insert_with(|| {
            // SAFETY: plain open; a null handle is checked below.
            let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
            Thread { handle, cpu: 0, busy: 0 }
        });
        if t.handle.is_null() {
            continue;
        }
        let now = cpu_time(t.handle);
        t.busy = now.saturating_sub(t.cpu);
        t.cpu = now;
    }
    threads.retain(|_, t| !t.handle.is_null());
}

/// A thread's kernel and user time, in 100 ns.
fn cpu_time(handle: HANDLE) -> u64 {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z, z, z, z);
    // SAFETY: a thread handle with query rights; plain structures.
    if unsafe { GetThreadTimes(handle, &mut a, &mut b, &mut k, &mut u) } == 0 {
        return 0;
    }
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    t(k) + t(u)
}

/// Where the process's modules are (start, end): a stack word in them may be a return address.
fn code_ranges() -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    // SAFETY: arrays sized for the calls; this process's own modules.
    unsafe {
        let process = GetCurrentProcess();
        let mut modules = vec![std::ptr::null_mut(); 1024];
        let mut needed = 0u32;
        if K32EnumProcessModules(process, modules.as_mut_ptr(), (modules.len() * size_of::<HANDLE>()) as u32, &mut needed) == 0 {
            return out;
        }
        for &m in &modules[..(needed as usize / size_of::<HANDLE>()).min(modules.len())] {
            let mut info: MODULEINFO = std::mem::zeroed();
            if K32GetModuleInformation(process, m, &mut info, size_of::<MODULEINFO>() as u32) != 0 {
                let start = info.lpBaseOfDll as u64;
                out.push((start, start + u64::from(info.SizeOfImage)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// Another thread of this process, busy: sampled, its instruction pointer and stack words in loaded code.
    #[test]
    fn samples_a_busy_thread() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static STOP: AtomicBool = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            // SAFETY: plain query.
            tx.send(unsafe { super::GetCurrentThreadId() }).unwrap();
            let mut x = 0u64;
            while !STOP.load(Ordering::Relaxed) {
                x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
            }
            x
        });
        let tid = rx.recv().unwrap();
        let mut threads = std::collections::HashMap::new();
        super::refresh(&mut threads);
        let handle = threads.get(&tid).expect("the worker is found").handle;
        let modules = super::code_ranges();
        let mut words = [0u64; super::STACK_WORDS];
        let rip = super::sample(handle, &mut words).expect("sampled");
        STOP.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        assert!(modules.iter().any(|&(a, b)| rip >= a && rip < b), "rip {rip:#x} in a module");
        assert!(words.iter().any(|&w| modules.iter().any(|&(a, b)| w >= a && w < b)), "a return address on the stack");
    }
}
