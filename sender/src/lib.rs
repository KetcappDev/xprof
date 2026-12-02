//! The game side of [xprof](https://github.com/KetcappDev/xprof): a live frame profiler for D3D12 renderers.
//!
//! ```no_run
//! use xprof_sender as xprof;
//!
//! // Once at start: what you measure. Does nothing unless the game runs with XPROF=1.
//! xprof::start(xprof::Config::new("myengine", 60.0, vec![
//!     xprof::Series::new("frame.ms", "Frame time", "ms"),
//!     xprof::Series::new("split.cpu", "CPU: recording", "ms").hint("fewer draws, more threads"),
//!     xprof::Series::new("split.gpu", "GPU", "ms"),
//!     xprof::Series::new("draws", "Draws", ""),
//! ]).parts("split").stack(&["split.cpu", "split.gpu"]).switches("MYENGINE_"));
//!
//! # let (frame_ms, cpu_ms, gpu_ms, draws) = (16.0, 9.0, 12.0, 3000.0);
//! # let fence = 0usize; let value = 1u64;
//! // Around work, waits and wakes (XPROF_SPANS=1): each frame taken apart in xprof.
//! {
//!     let _s = xprof::span("record shadows");
//!     // ...
//! }
//! {
//!     let _w = xprof::wait_gpu(fence, value); // a fence wait
//!     // ...
//! }
//!
//! // Right after Present: one line with this frame's numbers, in the series' order.
//! xprof::frame(&[frame_ms, cpu_ms, gpu_ms, draws]);
//! ```
//!
//! Nothing here ever blocks the game: lines go to bounded queues that a thread of its own writes to xprof,
//! and what does not fit is dropped and counted (xprof shows the count). Every call is a few atomic loads
//! when xprof is off.

use std::borrow::Cow;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(all(windows, target_arch = "x86_64"))]
mod sampler;

/// A number sent every frame: its key (as other places name it), what xprof calls it, its unit, a hint shown
/// next to it when it is the largest part of a frame, and which way is better.
#[derive(Clone, Debug)]
pub struct Series {
    pub key: &'static str,
    pub label: &'static str,
    pub unit: &'static str,
    pub hint: &'static str,
    pub better: &'static str,
}

impl Series {
    pub const fn new(key: &'static str, label: &'static str, unit: &'static str) -> Self {
        Self { key, label, unit, hint: "", better: "lower" }
    }

    /// What helps when this is the largest part of a frame.
    pub const fn hint(mut self, hint: &'static str) -> Self {
        self.hint = hint;
        self
    }

    /// More is better (frames a second, hits…).
    pub const fn higher_is_better(mut self) -> Self {
        self.better = "higher";
        self
    }
}

/// Handles a command from xprof (its words: `["disasm", "<hash>"]`) and gives the lines to answer with
/// (whole JSON objects, as [`send_line`] takes them); unknown commands get none.
pub type Commands = Box<dyn Fn(&[&str]) -> Vec<String> + Send + Sync>;

/// What [`start`] sends xprof first, and how the sender runs.
pub struct Config {
    app: String,
    target_fps: f64,
    series: Vec<Series>,
    frame: &'static str,
    parts: &'static str,
    stack: Vec<&'static str>,
    plumbing: Vec<String>,
    meta: Vec<(String, String)>,
    switch_prefix: Option<String>,
    addr: Option<String>,
    enabled: Option<bool>,
    spans: Option<bool>,
    sample_hz: u32,
    sample_busiest: usize,
    commands: Option<Commands>,
}

impl Config {
    /// `series`: every number [`frame`] sends, in that order; the first is the frame time.
    pub fn new(app: impl Into<String>, target_fps: f64, series: Vec<Series>) -> Self {
        let frame = series.first().map_or("frame.ms", |s| s.key);
        Self {
            app: app.into(),
            target_fps,
            series,
            frame,
            parts: "",
            stack: Vec::new(),
            plumbing: Vec::new(),
            meta: Vec::new(),
            switch_prefix: None,
            addr: None,
            enabled: None,
            spans: None,
            sample_hz: 1000,
            sample_busiest: 8,
            commands: None,
        }
    }

    /// The key of the frame-time series (default: the first).
    pub fn frame_series(mut self, key: &'static str) -> Self {
        self.frame = key;
        self
    }

    /// The prefix of the series that make up a frame (`"split"` for `split.cpu`, `split.gpu`…): the frame
    /// chart's bar parts.
    pub fn parts(mut self, prefix: &'static str) -> Self {
        self.parts = prefix;
        self
    }

    /// The parts that run one after another (stacked in the frame chart); the rest run beside them.
    pub fn stack(mut self, keys: &[&'static str]) -> Self {
        self.stack = keys.to_vec();
        self
    }

    /// Code prefixes of your own wrappers around locks and waits (`"myengine::sync"`): a sample there counts
    /// for its caller. This crate's own code always does.
    pub fn plumbing(mut self, prefix: impl Into<String>) -> Self {
        self.plumbing.push(prefix.into());
        self
    }

    /// Shown in xprof's top bar (a profile, a build, a scene…).
    pub fn meta(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.meta.push((key.into(), value.into()));
        self
    }

    /// The environment variables starting with `prefix` are the run's switches: xprof's Compare lists the
    /// ones that differ between two runs.
    pub fn switches(mut self, prefix: impl Into<String>) -> Self {
        self.switch_prefix = Some(prefix.into());
        self
    }

    /// Where xprof listens (default: `XPROF_ADDR`, else `127.0.0.1:4241`).
    pub fn addr(mut self, addr: impl Into<String>) -> Self {
        self.addr = Some(addr.into());
        self
    }

    /// On or off whatever `XPROF` says.
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = Some(on);
        self
    }

    /// Events (spans, waits, samples) on or off whatever `XPROF_SPANS` says.
    pub fn spans(mut self, on: bool) -> Self {
        self.spans = Some(on);
        self
    }

    /// Samples a second of each sampled thread (0: none; default 1000), and how many of the busiest threads
    /// are sampled besides those that call [`sample_this_thread`] (default 8).
    pub fn sampling(mut self, hz: u32, busiest: usize) -> Self {
        self.sample_hz = hz;
        self.sample_busiest = busiest;
        self
    }

    /// Answers xprof's commands (`shaders`, `disasm <hash>`, `skip <hash> on|off`, `capture`…; see the
    /// integration guide).
    pub fn commands(mut self, handler: impl Fn(&[&str]) -> Vec<String> + Send + Sync + 'static) -> Self {
        self.commands = Some(Box::new(handler));
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Span,
    Calls,
    Wait,
    Wake,
    Kernel,
    Frame,
    Poll,
    Sample,
}

struct Event {
    kind: Kind,
    thread: u32,
    t0: u64,
    dur: u64,
    name: Cow<'static, str>,
    a: u64,
    b: u64,
    stack: Option<Box<[u64]>>,
}

struct Sender {
    lines: SyncSender<String>,
    events: SyncSender<Event>,
    lost: AtomicU64,
    frame: AtomicU64,
    series: usize,
    start: Instant,
    spans: bool,
    dropped: Mutex<Vec<(String, u64)>>,
}

static SENDER: OnceLock<Sender> = OnceLock::new();
/// Off for good once xprof went away.
static GONE: AtomicBool = AtomicBool::new(false);

fn sender() -> Option<&'static Sender> {
    SENDER.get().filter(|_| !GONE.load(Relaxed))
}

/// Whether xprof is listening and [`start`] connected to it.
pub fn on() -> bool {
    sender().is_some()
}

/// Whether events (spans, waits, wakes, samples) are sent.
pub fn spans_on() -> bool {
    sender().is_some_and(|s| s.spans)
}

/// Microseconds on the clock of every event and present (since [`start`]).
pub fn now_us() -> u64 {
    SENDER.get().map_or(0, |s| s.start.elapsed().as_micros() as u64)
}

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

#[cfg(windows)]
fn thread_id() -> u32 {
    thread_local! {
        static ID: u32 = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    }
    ID.with(|id| *id)
}

#[cfg(not(windows))]
fn thread_id() -> u32 {
    0
}

/// A string as a JSON string (with its quotes).
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn number(v: f64) -> String {
    if v.is_finite() { format!("{v}") } else { "null".into() }
}

/// Connects to xprof and sends `config` (when `XPROF=1`, or [`Config::enabled`]). True if connected; false
/// leaves every other call a no-op. Call once, early, from any thread.
pub fn start(config: Config) -> bool {
    if SENDER.get().is_some() {
        return on();
    }
    if !config.enabled.unwrap_or_else(|| env_on("XPROF")) {
        return false;
    }
    let addr = config.addr.clone().or_else(|| std::env::var("XPROF_ADDR").ok()).unwrap_or_else(|| "127.0.0.1:4241".into());
    let Some(stream) = addr
        .parse()
        .ok()
        .and_then(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_millis(300)).ok())
    else {
        return false;
    };
    stream.set_nodelay(true).ok();
    let spans = config.spans.unwrap_or_else(|| env_on("XPROF_SPANS"));
    let (lines, lines_rx) = sync_channel::<String>(256);
    let (events, events_rx) = sync_channel::<Event>(1 << 16);
    let sender = Sender {
        lines,
        events,
        lost: AtomicU64::new(0),
        frame: AtomicU64::new(0),
        series: config.series.len(),
        start: Instant::now(),
        spans,
        dropped: Mutex::new(Vec::new()),
    };
    if SENDER.set(sender).is_err() {
        return on();
    }
    let hello = hello(&config);
    if let Ok(reader) = stream.try_clone() {
        let commands = config.commands;
        std::thread::Builder::new().name("xprof-commands".into()).spawn(move || listen(reader, commands)).ok();
    }
    std::thread::Builder::new().name("xprof-sender".into()).spawn(move || write(stream, hello, lines_rx, events_rx)).ok();
    #[cfg(all(windows, target_arch = "x86_64"))]
    if spans && config.sample_hz > 0 {
        sampler::start(config.sample_hz, config.sample_busiest);
    }
    true
}

fn hello(c: &Config) -> String {
    let list = |v: &mut dyn Iterator<Item = String>| v.collect::<Vec<_>>().join(",");
    let series = list(&mut c.series.iter().map(|s| {
        format!(
            "{{\"key\":{},\"label\":{},\"unit\":{},\"hint\":{},\"better\":{}}}",
            json_string(s.key),
            json_string(s.label),
            json_string(s.unit),
            json_string(s.hint),
            json_string(s.better)
        )
    }));
    let mut meta = c.meta.clone();
    if let Some(prefix) = &c.switch_prefix {
        let mut switches: Vec<String> =
            std::env::vars().filter(|(k, _)| k.starts_with(prefix.as_str())).map(|(k, v)| format!("{k}={v}")).collect();
        switches.sort();
        meta.push(("Switches".into(), switches.join(" ")));
    }
    let meta = list(&mut meta.iter().map(|(k, v)| format!("{}:{}", json_string(k), json_string(v))));
    let plumbing = list(&mut std::iter::once("xprof_sender::".to_string()).chain(c.plumbing.iter().cloned()).map(|p| json_string(&p)));
    let stack = list(&mut c.stack.iter().map(|s| json_string(s)));
    format!(
        "{{\"hello\":{{\"app\":{},\"pid\":{},\"frame\":{},\"parts\":{},\"target_fps\":{},\"stack\":[{stack}],\"plumbing\":[{plumbing}],\"meta\":{{{meta}}},\"series\":[{series}]}}}}",
        json_string(&c.app),
        std::process::id(),
        json_string(c.frame),
        json_string(c.parts),
        number(c.target_fps),
    )
}

/// The writer thread: the hello, then lines and event batches as they come, until xprof goes away.
fn write(stream: std::net::TcpStream, hello: String, lines: Receiver<String>, events: Receiver<Event>) {
    #[cfg(all(windows, target_arch = "x86_64"))]
    sampler::exclude_this_thread();
    let mut out = std::io::BufWriter::with_capacity(1 << 16, stream);
    let mut ok = writeln!(out, "{hello}").is_ok() && out.flush().is_ok();
    let mut batch = String::with_capacity(1 << 20);
    while ok {
        // Events for a few milliseconds, a batch at most 8192 long.
        let mut n = 0;
        batch.clear();
        batch.push_str("{\"e\":[");
        let until = Instant::now() + Duration::from_millis(4);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match events.recv_timeout(left) {
                Ok(e) => {
                    if n > 0 {
                        batch.push(',');
                    }
                    push_event(&mut batch, &e);
                    n += 1;
                    if n == 8192 {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if n > 0 {
            let lost = SENDER.get().map_or(0, |s| s.lost.swap(0, Relaxed));
            batch.push_str(&format!("],\"lost\":{lost}}}"));
            ok &= writeln!(out, "{batch}").is_ok();
        }
        while let Ok(line) = lines.try_recv() {
            ok &= writeln!(out, "{line}").is_ok();
        }
        ok &= out.flush().is_ok();
    }
    GONE.store(true, Relaxed);
}

fn push_event(out: &mut String, e: &Event) {
    use std::fmt::Write;
    let _ = write!(out, "[\"{:?}\",{},{},{},{},{},{},", e.kind, e.thread, e.t0, e.dur, json_string(&e.name), e.a, e.b);
    match &e.stack {
        Some(frames) => {
            out.push('[');
            for (i, f) in frames.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{f}");
            }
            out.push_str("]]");
        }
        None => out.push_str("null]"),
    }
}

/// The reader thread: xprof's commands, answered by the handler.
fn listen(stream: std::net::TcpStream, handler: Option<Commands>) {
    #[cfg(all(windows, target_arch = "x86_64"))]
    sampler::exclude_this_thread();
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let Some(h) = &handler {
            for answer in h(&words) {
                send_line(answer);
            }
        }
    }
}

/// A whole JSON object to xprof as one line (the extras of the integration guide: shader states, captures…).
/// Dropped if the queue is full.
pub fn send_line(line: String) {
    if let Some(s) = sender() {
        let _ = s.lines.try_send(line);
    }
}

pub(crate) fn push(kind: Kind, t0: u64, dur: u64, name: Cow<'static, str>, a: u64, b: u64, stack: Option<Box<[u64]>>, thread: u32) {
    let Some(s) = sender().filter(|s| s.spans) else { return };
    let e = Event { kind, thread, t0, dur, name, a, b, stack };
    if let Err(TrySendError::Full(_)) = s.events.try_send(e) {
        s.lost.fetch_add(1, Relaxed);
    }
}

/// After `Present` returns, on the presenting thread: this frame's values in the series' order (fewer: the
/// rest are missing; NaN: missing). Also marks the present for the frame breakdown.
pub fn frame(values: &[f64]) {
    let Some(s) = sender() else { return };
    let t = now_us();
    push(Kind::Frame, t, 0, Cow::Borrowed("present"), 0, 0, None, thread_id());
    let n = s.frame.fetch_add(1, Relaxed) + 1;
    let mut line = format!("{{\"f\":[{n},{},{t}", number(t as f64 / 1e6));
    for i in 0..s.series {
        line.push(',');
        line.push_str(&values.get(i).map_or("null".into(), |v| number(*v)));
    }
    line.push_str("]}");
    let _ = s.lines.try_send(line);
    let dropped = std::mem::take(&mut *s.dropped.lock().unwrap_or_else(|e| e.into_inner()));
    if !dropped.is_empty() {
        let parts: Vec<String> = dropped.iter().map(|(why, n)| format!("{}:{n}", json_string(why))).collect();
        let _ = s.lines.try_send(format!("{{\"dropped\":{{{}}},\"q\":{t}}}", parts.join(",")));
    }
}

/// A draw or dispatch left out, and why (name its shader's hash in `why` so xprof can tie them). Counted and
/// sent with the next frame.
pub fn dropped(why: &str) {
    let Some(s) = sender() else { return };
    let mut d = s.dropped.lock().unwrap_or_else(|e| e.into_inner());
    match d.iter_mut().find(|(w, _)| w == why) {
        Some((_, n)) => *n += 1,
        None => d.push((why.to_string(), 1)),
    }
}

/// A shader's state as it is compiled or translated: `state` is `translated`, `failed` (its draws are
/// dropped) or `not yet`.
pub fn shader(hash: &str, stage: &str, state: &str, error: Option<&str>, bytes: usize) {
    send_line(format!(
        "{{\"shader\":{{\"hash\":{},\"stage\":{},\"state\":{},\"error\":{},\"bytes\":{bytes}}}}}",
        json_string(hash),
        json_string(stage),
        json_string(state),
        error.map_or("null".into(), json_string)
    ));
}

/// Something measured from now until it is dropped ([`span`], [`wait`]…).
#[must_use = "it measures until it is dropped"]
pub struct Timed {
    kind: Kind,
    t0: u64,
    name: Cow<'static, str>,
    a: u64,
    b: u64,
}

impl Drop for Timed {
    fn drop(&mut self) {
        if self.t0 != u64::MAX {
            let t = now_us();
            push(self.kind, self.t0, t.saturating_sub(self.t0), std::mem::take(&mut self.name), self.a, self.b, None, thread_id());
        }
    }
}

fn timed(kind: Kind, name: Cow<'static, str>, a: u64, b: u64) -> Timed {
    let t0 = if spans_on() { now_us() } else { u64::MAX };
    Timed { kind, t0, name, a, b }
}

/// A step of your work on this thread (spans inside spans nest).
pub fn span(name: impl Into<Cow<'static, str>>) -> Timed {
    timed(Kind::Span, name.into(), 0, 0)
}

/// Time inside calls an application makes into you (translation layers).
pub fn calls(name: impl Into<Cow<'static, str>>) -> Timed {
    timed(Kind::Calls, name.into(), 0, 0)
}

/// This thread blocks on `object` (the address of a lock, a condition, an event: [`addr`]) until dropped. A
/// [`wake`] of the same object by another thread is what ties the two threads on xprof's critical path.
pub fn wait(object: usize) -> Timed {
    timed(Kind::Wait, Cow::Borrowed("wait"), object as u64, 0)
}

/// This thread waits for the GPU: `fence` (the fence's address) to reach `value`.
pub fn wait_gpu(fence: usize, value: u64) -> Timed {
    timed(Kind::Wait, Cow::Borrowed("fence"), fence as u64, value.max(1))
}

/// This thread spins on a value.
pub fn poll(name: impl Into<Cow<'static, str>>) -> Timed {
    timed(Kind::Poll, name.into(), 0, 0)
}

/// Time in an operating-system call worth naming.
pub fn kernel(name: impl Into<Cow<'static, str>>) -> Timed {
    timed(Kind::Kernel, name.into(), 0, 0)
}

/// This thread released `object` (unlock, notify, set an event, signal a fence): ends the waits on it.
pub fn wake(object: usize) {
    if spans_on() {
        push(Kind::Wake, now_us(), 0, Cow::Borrowed("wake"), object as u64, 0, None, thread_id());
    }
}

/// The address of `x`, as [`wait`] and [`wake`] name objects (a `static` gets its name from your symbols).
pub fn addr<T: ?Sized>(x: &T) -> usize {
    x as *const T as *const u8 as usize
}

/// Samples this thread always (besides the busiest ones), from now on.
pub fn sample_this_thread() {
    #[cfg(all(windows, target_arch = "x86_64"))]
    sampler::register(thread_id());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_what_xprof_reads() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let config = Config::new("test", 60.0, vec![Series::new("frame.ms", "Frame time", "ms"), Series::new("draws", "Draws", "")])
            .meta("Profile", "high")
            .addr(addr)
            .enabled(true)
            .spans(true)
            .sampling(0, 0)
            .commands(|w| if w == ["ping"] { vec!["{\"pong\":1}".into()] } else { vec![] });
        assert!(start(config));
        let (mut stream, _) = listener.accept().unwrap();
        static LOCK: u8 = 0;
        {
            let _s = span("record");
            let _w = wait(addr_of_lock(&LOCK));
        }
        wake(addr_of_lock(&LOCK));
        frame(&[16.5, 3000.0]);
        dropped("shader ab12 failed");
        frame(&[f64::NAN]);
        stream.write_all(b"ping\n").unwrap();
        let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
        let hello = lines.next().unwrap();
        assert!(hello.starts_with("{\"hello\":{\"app\":\"test\""), "{hello}");
        assert!(hello.contains("\"plumbing\":[\"xprof_sender::\"]"));
        assert!(hello.contains("\"meta\":{\"Profile\":\"high\"}"));
        let mut seen = Vec::new();
        for line in lines.by_ref().take(8) {
            seen.push(line.clone());
            if line.contains("pong") {
                break;
            }
        }
        let all = seen.join("\n");
        assert!(all.contains("[\"Span\","), "{all}");
        assert!(all.contains("\"Wait\","));
        assert!(all.contains("\"Wake\","));
        assert!(all.contains("\"Frame\","));
        assert!(all.contains(",16.5,3000]}"), "{all}");
        assert!(all.contains(",null,null]}"));
        assert!(all.contains("{\"dropped\":{\"shader ab12 failed\":1}"));
        assert!(all.contains("{\"pong\":1}"));
    }

    fn addr_of_lock(x: &'static u8) -> usize {
        addr(x)
    }
}
