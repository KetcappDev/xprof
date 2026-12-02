//! Runs: what a game sends while it plays (the layer's `xprof` module), saved as it comes so a run can be taken
//! apart after the game has closed.
//!
//! The wire is one JSON object a line: first `{"hello": …}` (the series the layer has, with labels), then
//! `{"f": [frame, seconds, q µs, value per series…]}` at every present, and `{"e": [[kind, thread, t0, dur, name,
//! a, b, stack], …]}` for the recorder's events (Diagnostics builds).
//!
//! A run is a folder in `%LOCALAPPDATA%\xprof\runs`:
//! - `frames.jsonl`: the hello and frame lines, and `{"m": [seconds, private MB, working set MB, commit left MB]}`
//!   and `{"s": [seconds, each of `sys::KEYS`]}` (Windows' counters about the game) that xprof samples itself;
//! - `shots/<label>.png`: screenshots of the game (see `shots`);
//! - `captures/frame-<n>.json`: captured frames (see `capture`);
//! - `events.bin`: every event, 40 bytes each ([`Event::bytes`]), read back a time window at a time;
//! - `names.jsonl`: `{"n": [id, text]}` for event names (game code already named by address, while the game ran)
//!   and `{"t": [thread, name]}`.

use crate::procmem::Names;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const ADDR: &str = "127.0.0.1:4241";

#[derive(Deserialize, Clone, Default)]
pub struct Hello {
    pub app: String,
    pub frame: String,
    pub parts: String,
    pub target_fps: f64,
    #[serde(default)]
    pub pid: u32,
    /// Parts of the frame that run one after another (stacked in the frame chart); the other parts run beside
    /// them, on other threads.
    #[serde(default)]
    pub stack: Vec<String>,
    /// Code prefixes of the sender's own recorder (its hooks, its locks): samples there count for their caller.
    #[serde(default)]
    pub plumbing: Vec<String>,
    #[serde(default)]
    pub meta: BTreeMap<String, String>,
    pub series: Vec<SeriesDef>,
}

#[derive(Deserialize, Clone)]
pub struct SeriesDef {
    pub key: String,
    pub label: String,
    pub unit: String,
    #[serde(default)]
    pub hint: String,
}

/// A shader as the layer told it.
#[derive(Clone, Default)]
pub struct ShaderInfo {
    pub stage: String,
    pub state: String,
    pub error: Option<String>,
    pub bytes: u64,
}

/// How a wave64 compute program runs on the host's 32-lane waves, as the layer worked it out (its
/// `waves` command): the way of lowering that translated it, what that does, the hand-written rewrites of the
/// program, whether some lanes give other results than on the original hardware, or why it does not translate.
#[derive(Clone, Default, Deserialize)]
pub struct WaveInfo {
    pub route: String,
    pub how: Option<String>,
    #[serde(default)]
    pub rewrites: Vec<String>,
    #[serde(default)]
    pub approximate: bool,
    pub error: Option<String>,
}

impl WaveInfo {
    /// In a word: "refused", "APPROXIMATE" or "exact".
    pub fn verdict(&self) -> &'static str {
        if self.error.is_some() {
            "refused"
        } else if self.approximate {
            "APPROXIMATE"
        } else {
            "exact"
        }
    }
}

/// What an event is (the layer recorder's kinds).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Span,
    Calls,
    Wait,
    Wake,
    Kernel,
    Sent,
    Frame,
    Told,
    Poll,
    Sample,
    Other,
    // Copy-back causality (after `Other`: the codes of saved runs stay as they were).
    /// Shaders (name) declared to write `b` bytes of game memory at `a`.
    Declare,
    /// The game's read at `a` waited for GPU work that may write from `b` on; name: why.
    Blame,
    /// `b` bytes copied back from the GPU for the buffer at game address `a`.
    Landed,
    /// `b` bytes of game memory sent to the GPU for the buffer at `a`.
    Uploaded,
    /// Why the work could not be done on the GPU, in detail (name): a copy at its place of `b >> 32` bytes to `a`, and
    /// the step reading `b & 0xffff_ffff` of them.
    Refused,
}

impl Kind {
    const ALL: [Kind; 16] = [
        Kind::Span,
        Kind::Calls,
        Kind::Wait,
        Kind::Wake,
        Kind::Kernel,
        Kind::Sent,
        Kind::Frame,
        Kind::Told,
        Kind::Poll,
        Kind::Sample,
        Kind::Other,
        Kind::Declare,
        Kind::Blame,
        Kind::Landed,
        Kind::Uploaded,
        Kind::Refused,
    ];

    fn of(s: &str) -> Kind {
        Kind::ALL.into_iter().find(|k| format!("{k:?}") == s).unwrap_or(Kind::Other)
    }
}

/// One event: a span of the layer's, a wait, a sample of a game thread…
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub kind: Kind,
    pub thread: u32,
    /// Start and length, microseconds on the frames' `q` clock.
    pub t0: u64,
    pub dur: u64,
    /// An id of [`Run::name`].
    pub name: u32,
    pub a: u64,
    pub b: u64,
}

const EVENT_BYTES: usize = 40;

impl Event {
    fn bytes(&self) -> [u8; EVENT_BYTES] {
        let mut b = [0u8; EVENT_BYTES];
        b[0] = self.kind as u8;
        b[4..8].copy_from_slice(&self.thread.to_le_bytes());
        b[8..16].copy_from_slice(&self.t0.to_le_bytes());
        b[16..20].copy_from_slice(&(self.dur.min(u64::from(u32::MAX)) as u32).to_le_bytes());
        b[20..24].copy_from_slice(&self.name.to_le_bytes());
        b[24..32].copy_from_slice(&self.a.to_le_bytes());
        b[32..40].copy_from_slice(&self.b.to_le_bytes());
        b
    }

    fn from(b: &[u8]) -> Event {
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        Event {
            kind: Kind::ALL.get(b[0] as usize).copied().unwrap_or(Kind::Other),
            thread: u32_at(4),
            t0: u64_at(8),
            dur: u64::from(u32_at(16)),
            name: u32_at(20),
            a: u64_at(24),
            b: u64_at(32),
        }
    }
}

/// Events in the file are found by these: so many in a row, and the range of their starts.
const CHUNK: u64 = 1 << 16;

#[derive(Clone, Copy)]
struct Chunk {
    first: u64,
    count: u64,
    min_t0: u64,
    max_t0: u64,
}

/// The longest an event may have begun before a window and still be looked for (a long wait).
const SLACK_US: u64 = 2_000_000;

#[derive(Default)]
pub struct Run {
    pub name: String,
    pub dir: PathBuf,
    pub hello: Hello,
    pub live: bool,
    /// Per frame: number, seconds since the run began, the present on the `q` clock (µs).
    pub n: Vec<u64>,
    pub t: Vec<f64>,
    pub q: Vec<u64>,
    /// Per series (in `hello.series` order), per frame; NaN where the layer had none.
    pub cols: Vec<Vec<f64>>,
    /// Seconds, private MB, working set MB, commit left MB.
    pub mem: Vec<[f64; 4]>,
    /// Seconds, then each of [`crate::sys::KEYS`] (Windows' own counters about the game).
    pub sys: Vec<[f64; 9]>,
    /// Shaders by hash: stage, state ("translated", "failed", "not yet"), error, translated bytes.
    pub shaders: BTreeMap<String, ShaderInfo>,
    /// Draws dropped over the run, by reason.
    pub dropped: BTreeMap<String, u64>,
    /// Original code of the shaders asked for (SP3 text), by hash.
    pub disasm: HashMap<String, String>,
    /// Shaders whose draws are turned off now, and whether the layer can (Diagnostics builds).
    pub skipped: Vec<String>,
    pub skip_works: Option<bool>,
    /// Functions called that the layer does not implement, and how often (as last told).
    pub stubs: BTreeMap<String, u64>,
    /// Wave64 compute programs by hash, once asked (`waves`), and how many there were when done.
    pub waves: BTreeMap<String, WaveInfo>,
    pub waves_done: Option<u64>,
    /// Frames captured (`captures/frame-<n>.json`), and why the last asked for is not there.
    pub captures: Vec<u64>,
    pub capture_error: Option<String>,
    /// The live connection's writing side: commands to the layer.
    control: Option<std::net::TcpStream>,
    pub lost: u64,
    pub events: u64,
    names: Vec<String>,
    name_ids: HashMap<String, u32>,
    threads: HashMap<u32, String>,
    /// Wait objects that are named (statics of the layer: its locks and conditions).
    objects: HashMap<u64, String>,
    chunks: Vec<Chunk>,
    out: Option<Out>,
}

/// The files of a live run.
struct Out {
    frames: std::io::BufWriter<std::fs::File>,
    events: std::io::BufWriter<std::fs::File>,
    names: std::io::BufWriter<std::fs::File>,
}

impl Run {
    pub fn col(&self, key: &str) -> Option<&Vec<f64>> {
        self.hello.series.iter().position(|s| s.key == key).map(|i| &self.cols[i])
    }

    pub fn name(&self, id: u32) -> &str {
        self.names.get(id as usize).map_or("?", String::as_str)
    }

    /// A wait object: its name when it is a static the symbols name, else its address.
    pub fn object(&self, a: u64) -> String {
        self.objects.get(&a).cloned().unwrap_or_else(|| format!("0x{a:x}"))
    }

    pub fn thread(&self, tid: u32) -> String {
        self.threads.get(&tid).cloned().unwrap_or_else(|| format!("thread {tid}"))
    }

    /// Sends `command` to the live game (`disasm <hash>`, `skip <hash> on|off`); false if it is not live.
    pub fn command(&mut self, command: &str) -> bool {
        self.control.as_mut().is_some_and(|c| writeln!(c, "{command}").is_ok())
    }

    pub fn is_live_game(&self) -> bool {
        self.live && self.control.is_some()
    }

    pub fn has_events(&self) -> bool {
        self.events > 0
    }

    /// A new live run, saved in its own folder.
    pub fn create(dir: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let open = |f: &str| std::fs::File::create(dir.join(f)).map(std::io::BufWriter::new);
        let out = Out { frames: open("frames.jsonl")?, events: open("events.bin")?, names: open("names.jsonl")? };
        Ok(Run { name: name_of(&dir), dir, live: true, out: Some(out), ..Default::default() })
    }

    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.name_ids.get(s) {
            return id;
        }
        let id = self.names.len() as u32;
        self.names.push(s.to_string());
        self.name_ids.insert(s.to_string(), id);
        if let Some(out) = self.out.as_mut() {
            writeln!(out.names, "{{\"n\":[{id},{}]}}", serde_json::Value::from(s)).ok();
        }
        id
    }

    fn name_object(&mut self, a: u64, names: &mut Names) {
        if a == 0 || self.objects.contains_key(&a) {
            return;
        }
        // Heap objects have no name (the address is kept as their name, once).
        let name = names.code(a);
        if let Some(out) = self.out.as_mut().filter(|_| !name.starts_with("0x")) {
            writeln!(out.names, "{{\"o\":[{a},{}]}}", serde_json::Value::from(name.as_str())).ok();
        }
        self.objects.insert(a, name);
    }

    fn name_thread(&mut self, tid: u32, names: Option<&mut Names>) {
        if self.threads.contains_key(&tid) {
            return;
        }
        let name = names.map_or_else(|| format!("thread {tid}"), |n| n.thread(tid));
        if let Some(out) = self.out.as_mut() {
            writeln!(out.names, "{{\"t\":[{tid},{}]}}", serde_json::Value::from(name.as_str())).ok();
        }
        self.threads.insert(tid, name);
    }

    fn push_event(&mut self, e: Event) {
        let at = self.events;
        self.events += 1;
        match self.chunks.last_mut() {
            Some(c) if c.count < CHUNK => {
                c.count += 1;
                c.min_t0 = c.min_t0.min(e.t0);
                c.max_t0 = c.max_t0.max(e.t0);
            }
            _ => self.chunks.push(Chunk { first: at, count: 1, min_t0: e.t0, max_t0: e.t0 }),
        }
        if let Some(out) = self.out.as_mut() {
            out.events.write_all(&e.bytes()).ok();
        }
    }

    /// One line of the wire (live: `names` names threads and game code while the game still runs) or of a saved
    /// `frames.jsonl`.
    pub fn take(&mut self, line: &str, mut names: Option<&mut Names>) {
        // A captured frame (megabytes): to a file of its own, with a screenshot of the game as it came; the run
        // keeps a note of it.
        if line.starts_with("{\"capture\":") && self.out.is_some() {
            self.captured(line);
            return;
        }
        // Its pixel history, once the card has run it: beside the capture.
        if line.starts_with("{\"pixels\":") && self.out.is_some() {
            if let Some(inner) = line.strip_prefix("{\"pixels\":").and_then(|s| s.trim_end().strip_suffix('}'))
                && let Ok(p) = serde_json::from_str::<crate::capture::Pixels>(inner)
            {
                let path = self.dir.join("captures").join(format!("frame-{}-pixels.json", p.frame));
                if let Err(e) = std::fs::write(&path, inner) {
                    self.capture_error = Some(format!("the pixel history was not saved: {e}"));
                }
            }
            return;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return };
        if let Some(c) = v.get("captured") {
            self.captures.push(c.get("frame").and_then(Value::as_u64).unwrap_or(0));
            return;
        }
        if let Some(e) = v.get("e").and_then(|e| e.as_array()) {
            let own = self.hello.plumbing.clone();
            self.lost += v.get("lost").and_then(|l| l.as_u64()).unwrap_or(0);
            for e in e.iter().filter_map(|e| e.as_array()).filter(|e| e.len() == 8) {
                let kind = Kind::of(e[0].as_str().unwrap_or(""));
                let thread = e[1].as_u64().unwrap_or(0) as u32;
                let a = e[5].as_u64().unwrap_or(0);
                // A sample's name is the code it was in, looked up now: after the game closes nobody can.
                let mut name = match (kind, names.as_deref_mut()) {
                    // With symbols, its source line too (after `detail::LINE`): which line of a function is hot.
                    (Kind::Sample, Some(n)) => {
                        // In the recorder's hooks or the standard library (a lock, a wrapper): the time is its
                        // caller's, the first frame on the stack that is neither.
                        let mut at = a;
                        if plumbing(&n.code(a), &own)
                            && let Some(stack) = e[7].as_array()
                            && let Some(f) = stack.iter().filter_map(|f| f.as_u64()).filter(|&f| f != 0).find(|&f| {
                                let c = n.code(f);
                                !c.contains("+0x") && !plumbing(&c, &own)
                            })
                        {
                            at = f;
                        }
                        let code = n.code(at);
                        let a = at;
                        match n.line(a).filter(|_| !code.contains("+0x")) {
                            Some(line) => format!("{code}{}{line}", crate::detail::LINE),
                            None => code,
                        }
                    }
                    _ => e[4].as_str().unwrap_or("").to_string(),
                };
                // Where a long call, a wait or a sample in Windows came from: the first caller on the stack that is
                // neither the recorder, the standard library nor Windows. "a long list call" says which call then.
                let windows_sample = kind == Kind::Sample && crate::detail::in_windows(&name);
                if (matches!(kind, Kind::Span | Kind::Wait | Kind::Refused) || windows_sample)
                    && let (Some(stack), Some(n)) = (e[7].as_array(), names.as_deref_mut())
                    && let Some(site) = site(n, stack.iter().filter_map(|f| f.as_u64()), &own)
                {
                    name = format!("{name} @ {site}");
                }
                let name = self.intern(&name);
                self.name_thread(thread, names.as_deref_mut());
                if matches!(kind, Kind::Wait | Kind::Wake)
                    && let Some(n) = names.as_deref_mut()
                {
                    self.name_object(a, n);
                }
                self.push_event(Event {
                    kind,
                    thread,
                    t0: e[2].as_u64().unwrap_or(0),
                    dur: e[3].as_u64().unwrap_or(0),
                    name,
                    a,
                    b: e[6].as_u64().unwrap_or(0),
                });
            }
            // Names are few and nothing reads the events without them: on disk at once (a crash keeps them).
            if let Some(out) = self.out.as_mut() {
                out.names.flush().ok();
            }
            return;
        }
        if let Some(out) = self.out.as_mut() {
            writeln!(out.frames, "{line}").ok();
            // About once a second: what is on disk is what a crash of xprof or of the PC keeps.
            if self.n.len() % 30 == 0 {
                out.frames.flush().ok();
                out.events.flush().ok();
            }
        }
        if let Some(h) = v.get("hello") {
            if let Ok(h) = serde_json::from_value::<Hello>(h.clone()) {
                self.cols = vec![Vec::new(); h.series.len()];
                self.hello = h;
            }
        } else if let Some(f) = v.get("f").and_then(|f| f.as_array()) {
            if f.len() < 3 + self.cols.len() {
                return;
            }
            self.n.push(f[0].as_u64().unwrap_or(0));
            self.t.push(f[1].as_f64().unwrap_or(0.0));
            self.q.push(f[2].as_u64().unwrap_or(0));
            for (i, col) in self.cols.iter_mut().enumerate() {
                col.push(f[3 + i].as_f64().unwrap_or(f64::NAN));
            }
        } else if let Some(s) = v.get("shader") {
            let text = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string);
            if let Some(hash) = text("hash") {
                let info = ShaderInfo {
                    stage: text("stage").unwrap_or_default(),
                    state: text("state").unwrap_or_default(),
                    error: text("error"),
                    bytes: s.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                };
                self.shaders.insert(hash, info);
            }
        } else if let Some(d) = v.get("dropped").and_then(Value::as_object) {
            for (why, n) in d {
                *self.dropped.entry(why.clone()).or_default() += n.as_u64().unwrap_or(0);
            }
        } else if let Some(d) = v.get("disasm") {
            if let (Some(h), Some(t)) = (d.get("hash").and_then(Value::as_str), d.get("text").and_then(Value::as_str)) {
                self.disasm.insert(h.to_string(), t.to_string());
            }
        } else if let Some(w) = v.get("wave") {
            if let (Some(h), Ok(info)) = (w.get("hash").and_then(Value::as_str), serde_json::from_value::<WaveInfo>(w.clone())) {
                self.waves.insert(h.to_string(), info);
            }
        } else if let Some(n) = v.get("waves_done").and_then(Value::as_u64) {
            self.waves_done = Some(n);
        } else if let Some(s) = v.get("stubs").and_then(Value::as_object) {
            self.stubs = s.iter().map(|(k, n)| (k.clone(), n.as_u64().unwrap_or(0))).collect();
        } else if let Some(list) = v.get("skipped").and_then(Value::as_array) {
            self.skipped = list.iter().filter_map(|h| h.as_str().map(str::to_string)).collect();
            self.skip_works = v.get("works").and_then(Value::as_bool);
        } else if let Some(m) = v.get("m").and_then(|m| m.as_array())
            && m.len() == 4
        {
            self.mem.push([0, 1, 2, 3].map(|i| m[i].as_f64().unwrap_or(f64::NAN)));
        } else if let Some(s) = v.get("s").and_then(|s| s.as_array())
            && s.len() == 9
        {
            self.sys.push(std::array::from_fn(|i| s[i].as_f64().unwrap_or(f64::NAN)));
        }
    }

    /// A `{"capture": …}` line: the frame to `captures/frame-<n>.json`, a screenshot to `shots/capture-<n>.png`
    /// (taken now: a frame or two after the captured one), and `{"captured": {"frame": n}}` in `frames.jsonl`.
    fn captured(&mut self, line: &str) {
        let Some(inner) = line.strip_prefix("{\"capture\":").and_then(|s| s.trim_end().strip_suffix('}')) else { return };
        let c: crate::capture::Capture = match serde_json::from_str(inner) {
            Ok(c) => c,
            Err(e) => {
                self.capture_error = Some(format!("the capture did not read: {e}"));
                return;
            }
        };
        if let Some(e) = c.error {
            self.capture_error = Some(e);
            return;
        }
        let dir = self.dir.join("captures");
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(format!("frame-{}.json", c.frame)), inner)) {
            self.capture_error = Some(format!("the capture was not saved: {e}"));
            return;
        }
        crate::shots::take(&self.dir, self.hello.pid, &format!("capture-{}", c.frame)).ok();
        if let Some(out) = self.out.as_mut() {
            writeln!(out.frames, "{{\"captured\":{{\"frame\":{}}}}}", c.frame).ok();
        }
        self.capture_error = None;
        self.captures.push(c.frame);
    }

    /// The `q` window of frame `i`: from the present before it to its own.
    pub fn window(&self, i: usize) -> Option<(u64, u64)> {
        Some((*self.q.get(i.checked_sub(1)?)?, *self.q.get(i)?))
    }

    /// The events that overlap `[from, to)`, read from the run's file.
    pub fn events_between(&mut self, from: u64, to: u64) -> Vec<Event> {
        if let Some(out) = self.out.as_mut() {
            out.events.flush().ok();
        }
        let Ok(mut f) = std::fs::File::open(self.dir.join("events.bin")) else { return Vec::new() };
        let mut out = Vec::new();
        let mut buf = Vec::new();
        for c in self.chunks.iter().filter(|c| c.min_t0 < to && c.max_t0 + SLACK_US > from) {
            buf.resize(c.count as usize * EVENT_BYTES, 0);
            if f.seek(SeekFrom::Start(c.first * EVENT_BYTES as u64)).is_err() || f.read_exact(&mut buf).is_err() {
                continue;
            }
            out.extend(buf.chunks_exact(EVENT_BYTES).map(Event::from).filter(|e| e.t0 < to && e.t0 + e.dur.max(1) > from));
        }
        out
    }

    /// A saved run: its folder.
    pub fn load(dir: &Path) -> std::io::Result<Self> {
        let mut run = Run { name: name_of(dir), dir: dir.to_path_buf(), ..Default::default() };
        for line in BufReader::new(std::fs::File::open(dir.join("frames.jsonl"))?).lines() {
            run.take(&line?, None);
        }
        if let Ok(f) = std::fs::File::open(dir.join("names.jsonl")) {
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                if let Some(n) = v.get("n").and_then(|n| n.as_array()) {
                    let (id, text) = (n[0].as_u64().unwrap_or(0) as usize, n[1].as_str().unwrap_or("").to_string());
                    if run.names.len() <= id {
                        run.names.resize(id + 1, String::new());
                    }
                    run.name_ids.insert(text.clone(), id as u32);
                    run.names[id] = text;
                } else if let Some(o) = v.get("o").and_then(|o| o.as_array()) {
                    run.objects.insert(o[0].as_u64().unwrap_or(0), o[1].as_str().unwrap_or("").to_string());
                } else if let Some(t) = v.get("t").and_then(|t| t.as_array()) {
                    run.threads.insert(t[0].as_u64().unwrap_or(0) as u32, t[1].as_str().unwrap_or("").to_string());
                }
            }
        }
        // The chunks: one pass over the file.
        if let Ok(f) = std::fs::File::open(dir.join("events.bin")) {
            let mut r = BufReader::with_capacity(1 << 20, f);
            let mut one = [0u8; EVENT_BYTES];
            while r.read_exact(&mut one).is_ok() {
                run.push_event(Event::from(&one));
            }
        }
        Ok(run)
    }
}

/// The first frame of `stack` that tells something: not the recorder or its hooks, not the standard library,
/// not Windows or the C runtime, and named (not a bare address).
/// Code whose time is its caller's: the standard library, and the sender's own recorder (`plumbing` in its hello).
const PLUMBING: [&str; 4] = ["std::", "core::", "alloc::", "parking_lot"];

/// Whether `code` is [`PLUMBING`] or one of the sender's `own` prefixes.
fn plumbing(code: &str, own: &[String]) -> bool {
    PLUMBING.iter().any(|s| code.starts_with(s)) || own.iter().any(|s| code.starts_with(s.as_str()))
}

fn site(names: &mut Names, stack: impl Iterator<Item = u64>, own: &[String]) -> Option<String> {
    const SKIP: [&str; 7] = [
        "ntdll",
        "KERNELBASE",
        "kernel32",
        "VCRUNTIME",
        "ucrtbase",
        "win32u",
        "0x",
    ];
    for a in stack.filter(|&a| a != 0).take(14) {
        let name = names.code(a);
        if !SKIP.iter().any(|s| name.starts_with(s)) && !plumbing(&name, own) {
            // With its source line where the symbols have one: the place to open.
            return Some(match names.line(a) {
                Some(line) => format!("{name} ({line})"),
                None => name,
            });
        }
    }
    None
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `%LOCALAPPDATA%\xprof`: `runs`, the launched games' output (`logs`), pictures of differences (`compare`).
pub fn xprof_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("xprof")
}

pub fn runs_dir() -> PathBuf {
    xprof_dir().join("runs")
}

/// Saved runs (folders), newest first, with their size in MB.
pub fn saved() -> Vec<(PathBuf, f64)> {
    let mut runs: Vec<(PathBuf, f64)> = std::fs::read_dir(runs_dir())
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.join("frames.jsonl").exists())
                .map(|p| {
                    let size: u64 = std::fs::read_dir(&p)
                        .map(|d| d.filter_map(Result::ok).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
                        .unwrap_or(0);
                    (p, size as f64 / 1048576.0)
                })
                .collect()
        })
        .unwrap_or_default();
    runs.sort_by(|a, b| b.0.cmp(&a.0));
    runs
}

pub type Shared = Arc<Mutex<Option<Run>>>;

/// Listens for the game; each connection is a new live run, saved as it comes.
pub fn listen(current: Shared, wake: impl Fn() + Send + Clone + 'static) -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(ADDR)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Ok(mut run) = Run::create(runs_dir().join(stamp())) else { continue };
            run.control = stream.try_clone().ok();
            *current.lock().unwrap() = Some(run);
            let sampler = sample_memory(current.clone());
            let mut names: Option<Names> = None;
            // The socket is read on its own thread, without the lock: while the window holds the run (taking a
            // frame apart), the game's lines queue here instead of backing up the socket, where the game drops
            // them (it never waits on the viewer).
            // ponytail: unbounded; a window busy for minutes would hold that much in memory.
            let (tx, rx) = std::sync::mpsc::channel::<String>();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            for line in rx {
                let mut guard = current.lock().unwrap();
                let Some(run) = guard.as_mut().filter(|r| r.live) else { break };
                if names.is_none() && run.hello.pid != 0 {
                    names = Some(Names::new(run.hello.pid));
                }
                // ponytail: names are looked up under the lock; the first seconds of a run can make the window
                // wait a little while every new code address is looked up once.
                run.take(&line, names.as_mut());
                drop(guard);
                wake();
            }
            sampler.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(run) = current.lock().unwrap().as_mut() {
                run.live = false;
                if let Some(out) = run.out.as_mut() {
                    out.frames.flush().ok();
                    out.events.flush().ok();
                    out.names.flush().ok();
                }
            }
            wake();
        }
    });
    Ok(())
}

/// Every second: the game process's memory and Windows' counters about it, on the run's clock (its last frame's
/// time).
fn sample_memory(current: Shared) -> Arc<std::sync::atomic::AtomicBool> {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = stop.clone();
    std::thread::spawn(move || {
        let mut sys: Option<crate::sys::Sys> = None;
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let Some((pid, t)) = current.lock().unwrap().as_ref().filter(|r| r.live).and_then(|r| Some((r.hello.pid, *r.t.last()?)))
            else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            let Some((private, ws)) = crate::procmem::process(pid) else { continue };
            let m = [t, private, ws, crate::procmem::commit_left().unwrap_or(f64::NAN)];
            let v = sys.get_or_insert_with(|| crate::sys::Sys::new(pid)).sample();
            let s: [f64; 9] = std::array::from_fn(|i| if i == 0 { t } else { v[i - 1] });
            let mut guard = current.lock().unwrap();
            let Some(run) = guard.as_mut().filter(|r| r.live) else { continue };
            run.mem.push(m);
            run.sys.push(s);
            if let Some(out) = run.out.as_mut() {
                writeln!(out.frames, "{{\"m\":[{:.3},{:.1},{:.1},{:.1}]}}", m[0], m[1], m[2], m[3]).ok();
                let values: Vec<String> = s.iter().map(|x| if x.is_finite() { format!("{x:.2}") } else { "null".into() }).collect();
                writeln!(out.frames, "{{\"s\":[{}]}}", values.join(",")).ok();
            }
        }
    });
    stop
}

/// Local date and time as `YYYY-MM-DD_HH-MM-SS` (folder names sort by it).
fn stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let (y, mo, d, h, mi, s) = civil(secs + crate::procmem::utc_offset_secs());
    format!("{y:04}-{mo:02}-{d:02}_{h:02}-{mi:02}-{s:02}")
}

fn civil(t: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (days, rem) = (t.div_euclid(86400), t.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Median and 95th percentile of the finite values.
pub fn med_p95(values: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let mut v: Vec<f64> = values.filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    Some((at(0.5), at(0.95)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = r#"{"hello":{"app":"x","frame":"frame.ms","parts":"split","target_fps":30,"pid":7,"meta":{"Profile":"SeriesX"},"series":[{"key":"frame.ms","label":"Frame time","unit":"ms","hint":"","better":"lower"},{"key":"split.gpu","label":"GPU","unit":"ms","hint":"lower DLSS","better":"lower"}]}}"#;

    #[test]
    fn saves_and_loads_a_run() {
        let dir = std::env::temp_dir().join(format!("xprof-run-{}", std::process::id()));
        let mut r = Run::create(dir.clone()).unwrap();
        r.take(HELLO, None);
        r.take(r#"{"f":[1,0.033,1000,33.3,null]}"#, None);
        r.take(r#"{"f":[2,0.070,2000,36.7,12.5]}"#, None);
        r.take(r#"{"e":[["Span",9,1100,300,"submit",0,0,null],["Wait",9,1500,100,"WaitForSingleObject",5,1,null],["Span",9,5000,10,"later",0,0,null]],"lost":3}"#, None);
        r.take(r#"{"shader":{"hash":"ab12","stage":"compute","state":"failed","error":"no wave32 lowering","bytes":0}}"#, None);
        r.take(r#"{"dropped":{"skipped shader ab12":3},"q":5}"#, None);
        r.take(r#"{"dropped":{"skipped shader ab12":2},"q":6}"#, None);
        r.take(r#"{"disasm":{"hash":"ab12","text":"s_endpgm"}}"#, None);
        r.take(r#"{"skipped":["ab12"],"works":true}"#, None);
        r.take(r#"{"stubs":{"xgameruntime method 0x40":7,"xapu.dll!XApuGetStatus":2}}"#, None);
        assert_eq!(r.stubs["xgameruntime method 0x40"], 7);
        assert_eq!(r.shaders["ab12"].error.as_deref(), Some("no wave32 lowering"));
        assert_eq!(r.dropped["skipped shader ab12"], 5);
        assert_eq!(r.disasm["ab12"], "s_endpgm");
        assert_eq!((r.skipped.clone(), r.skip_works), (vec!["ab12".to_string()], Some(true)));
        r.take("not json", None);
        assert_eq!(r.hello.pid, 7);
        assert_eq!(r.col("frame.ms").unwrap(), &vec![33.3, 36.7]);
        assert!(r.col("split.gpu").unwrap()[0].is_nan());
        let between = r.events_between(1000, 2000);
        assert_eq!(between.len(), 2);
        assert_eq!(r.name(between[1].name), "WaitForSingleObject");
        assert_eq!((between[1].kind, between[1].a, between[1].b), (Kind::Wait, 5, 1));
        r.out.take();
        let back = Run::load(&dir).unwrap();
        assert_eq!(back.n, vec![1, 2]);
        assert_eq!(back.events, 3);
        assert_eq!(back.name(back.events_between_owned(1000, 2000)[0].name), "submit");
        std::fs::remove_dir_all(dir).ok();
        assert_eq!(med_p95([3.0, 1.0, f64::NAN, 2.0].into_iter()), Some((2.0, 3.0)));
    }

    impl Run {
        fn events_between_owned(&self, from: u64, to: u64) -> Vec<Event> {
            let mut copy = Run { dir: self.dir.clone(), chunks: self.chunks.clone(), ..Default::default() };
            copy.events_between(from, to)
        }
    }

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(951782400 + 3661), (2000, 2, 29, 1, 1, 1));
    }
}
