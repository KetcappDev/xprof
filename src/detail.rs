//! One frame taken apart: per thread, what ran inside what (a tree like Unity's Hierarchy), how long, and what
//! was sampled of the game's own code; against the frames before it, what grew; and across threads, what spends
//! the most time of its own.

use crate::live::{Event, Kind, Run};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Domain {
    Layer,
    Game,
    Wait,
    Kernel,
}

impl Domain {
    pub fn label(self) -> &'static str {
        match self {
            Domain::Layer => "Layer",
            Domain::Game => "Game",
            Domain::Wait => "Wait",
            Domain::Kernel => "Windows",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    /// The events' name id, for finding them again (`u32::MAX`: a group of samples).
    pub id: u32,
    pub domain: Domain,
    pub total_us: u64,
    pub self_us: u64,
    pub calls: u32,
    pub children: Vec<Node>,
}

pub struct ThreadTree {
    pub tid: u32,
    pub name: String,
    pub game: bool,
    /// Time working (not waiting), and waiting, inside the frame.
    pub work_us: u64,
    /// Game code it ran (sampled), not Windows' waiting calls.
    pub game_us: u64,
    pub wait_us: u64,
    pub roots: Vec<Node>,
}

/// A row of "what grew": the path (thread / outer / inner), this frame, the median before it.
pub struct Grew {
    pub path: String,
    pub domain: Domain,
    pub now_us: u64,
    pub was_us: u64,
}

/// A row of the self-time view: summed over every thread.
pub struct SelfRow {
    pub name: String,
    pub id: u32,
    pub domain: Domain,
    pub self_us: u64,
    pub calls: u32,
    pub threads: usize,
}

pub struct Frame {
    pub index: usize,
    pub from: u64,
    pub to: u64,
    /// The frame's own events (for its time line and a row's occurrences).
    pub events: Vec<Event>,
    pub threads: Vec<ThreadTree>,
    pub grew: Vec<Grew>,
    pub by_self: Vec<SelfRow>,
    /// What was copied back from the GPU, per buffer, with the shaders that made it necessary.
    pub copy_back: Vec<Transfer>,
    /// What was sent to the GPU, per buffer.
    pub uploads: Vec<Transfer>,
    /// Where the game's read of memory the GPU may write made the layer wait.
    pub stalls: Vec<Stall>,
    /// The critical path, newest first ([`critical_path`]).
    pub path: Vec<Step>,
}

/// Bytes moved for one buffer in a frame.
pub struct Transfer {
    /// Game address the buffer's moved pieces begin at.
    pub address: u64,
    pub bytes: u64,
    pub times: u32,
    pub took_us: u64,
    /// Shaders declared to write this memory (in this frame or the ones before it), most often first.
    pub by: Vec<(String, u32)>,
}

pub struct Stall {
    pub took_us: u64,
    /// The game's read, and the start of the declared write it waited for.
    pub read_at: u64,
    pub waits_for: u64,
    pub why: String,
    pub thread: String,
    pub by: Vec<(String, u32)>,
    /// Why it could not be done on the GPU, in detail (the layer's refusal as the wait began), if recorded.
    pub detail: Option<String>,
}

/// A piece of the frame's critical path: on `thread`, from `t0` to `t1`, what it did.
pub struct Step {
    pub thread: u32,
    pub what: String,
    pub domain: Domain,
    pub t0: u64,
    pub t1: u64,
    /// For a wait handed over: the thread that ended it.
    pub woken_by: Option<u32>,
}

/// How long after a wait ends its release may be recorded (the release is recorded just before the call).
const WAKE_SLACK_US: u64 = 200;

/// The other thread that released `w` (a wait) and when: the last release of its object while it waited.
pub fn waker(events: &[Event], w: &Event) -> Option<(u32, u64)> {
    let end = w.t0 + w.dur;
    events
        .iter()
        .filter(|e| e.kind == Kind::Wake && e.a == w.a && e.thread != w.thread && e.t0 >= w.t0 && e.t0 <= end + WAKE_SLACK_US)
        .map(|e| (e.thread, e.t0))
        .max_by_key(|x| x.1)
}

/// What `thread` spent `[t0, t1)` on (while another waited for it): its step that overlaps the time most,
/// leaving out the ones that cover all of it (the context it ran in), else its samples' code.
pub fn spent(run: &Run, events: &[Event], thread: u32, t0: u64, t1: u64) -> String {
    let mut by: BTreeMap<String, u64> = BTreeMap::new();
    for e in events.iter().filter(|e| e.thread == thread && matches!(e.kind, Kind::Span | Kind::Calls | Kind::Kernel | Kind::Wait)) {
        let (a, b) = (e.t0.max(t0), (e.t0 + e.dur).min(t1));
        if b > a && !(e.t0 <= t0 && e.t0 + e.dur >= t1 && t1 - t0 > 50) {
            *by.entry(label(run, e)).or_default() += b - a;
        }
    }
    if let Some((what, _)) = by.into_iter().max_by_key(|x| x.1) {
        return what;
    }
    let mut samples: BTreeMap<u32, u32> = BTreeMap::new();
    for e in events.iter().filter(|e| e.thread == thread && e.kind == Kind::Sample && e.t0 >= t0 && e.t0 < t1) {
        *samples.entry(e.name).or_default() += 1;
    }
    match samples.into_iter().max_by_key(|s| s.1) {
        Some((id, _)) => format!("{} (sampled)", sample_label(run.name(id))),
        None if run.thread(thread).starts_with("thread ") => "game code (this thread was not sampled)".into(),
        None => "nothing recorded".into(),
    }
}

/// The chain the frame's present came out of, newest first: start at the present, and walking back in time,
/// follow what the thread did; where it waited and another thread released it, go on from that thread.
/// Each microsecond of the frame is on one step: speeding up anything off the path cannot shorten the frame.
fn critical_path(run: &Run, all: &[Event], from: u64, to: u64) -> Vec<Step> {
    let mut by_thread: BTreeMap<u32, Vec<&Event>> = BTreeMap::new();
    for e in all.iter().filter(|e| matches!(e.kind, Kind::Span | Kind::Calls | Kind::Kernel | Kind::Wait | Kind::Poll | Kind::Sample)) {
        by_thread.entry(e.thread).or_default().push(e);
    }
    // The thread that presented: its frame mark nearest the end of the window.
    let presenter = all
        .iter()
        .filter(|e| e.kind == Kind::Frame)
        .min_by_key(|e| e.t0.abs_diff(to))
        .map(|e| e.thread)
        .or_else(|| by_thread.keys().next().copied());
    let Some(mut thread) = presenter else { return Vec::new() };
    let mut t = to;
    let mut steps: Vec<Step> = Vec::new();
    let push = |steps: &mut Vec<Step>, thread: u32, what: String, domain: Domain, t0: u64, t1: u64, woken_by: Option<u32>| {
        if t1 <= t0 && woken_by.is_none() {
            return;
        }
        match steps.last_mut() {
            Some(s) if s.thread == thread && s.what == what && s.t0 <= t1 + 1 => s.t0 = t0.min(s.t0),
            _ => steps.push(Step { thread, what, domain, t0, t1, woken_by }),
        }
    };
    for _ in 0..2000 {
        if t <= from {
            break;
        }
        let events = by_thread.get(&thread).map(Vec::as_slice).unwrap_or(&[]);
        let covering = |pred: &dyn Fn(&Event) -> bool| {
            events.iter().copied().filter(|e| pred(e) && e.t0 < t && t <= e.t0 + e.dur).max_by_key(|e| e.t0)
        };
        if let Some(w) = covering(&|e| matches!(e.kind, Kind::Wait | Kind::Poll)) {
            let what = label(run, w);
            match waker(all, w).filter(|&(_, tw)| tw < t) {
                Some((other, tw)) => {
                    // Released by another thread: what that thread did before is the path.
                    push(&mut steps, thread, what, Domain::Wait, tw.max(from), t, Some(other));
                    thread = other;
                    t = tw;
                }
                None => {
                    // Waited for the GPU, or for something not recorded: the wait is on the path itself.
                    let t0 = w.t0.max(from);
                    push(&mut steps, thread, what, Domain::Wait, t0, t, None);
                    t = t0;
                }
            }
            continue;
        }
        if let Some(s) = covering(&|e| matches!(e.kind, Kind::Span | Kind::Calls | Kind::Kernel)) {
            // Back only to the end of the last thing inside it (a wait in a step): that is the path's next step,
            // not part of this one.
            let inner = events
                .iter()
                .filter(|e| e.kind != Kind::Sample && !std::ptr::eq(**e, s) && e.t0 >= s.t0 && e.t0 + e.dur > s.t0 && e.t0 + e.dur < t)
                .map(|e| e.t0 + e.dur)
                .max();
            let t0 = inner.unwrap_or(s.t0).max(from);
            let d = if s.kind == Kind::Kernel { Domain::Kernel } else { Domain::Layer };
            push(&mut steps, thread, label(run, s), d, t0, t, None);
            t = t0;
            continue;
        }
        // Nothing recorded: the game's own code if it was sampled there, else untracked, back to the thread's
        // last recorded event.
        let before = events.iter().filter(|e| e.kind != Kind::Sample).map(|e| e.t0 + e.dur).filter(|&end| end < t).max().unwrap_or(from).max(from);
        let mut counted: BTreeMap<u32, u32> = BTreeMap::new();
        for e in events.iter().filter(|e| e.kind == Kind::Sample && e.t0 >= before && e.t0 < t) {
            *counted.entry(e.name).or_default() += 1;
        }
        // A gap shorter than the sampler's period (a few ms a thread) mostly holds no sample: take the nearest
        // sample of the thread outside any recorded event, within 10 ms (the same code, over many frames).
        let nearest = || {
            let free = |s: &&Event| !events.iter().any(|e| e.kind != Kind::Sample && e.t0 <= s.t0 && s.t0 < e.t0 + e.dur);
            let mid = (before + t) / 2;
            events.iter().copied().filter(|e| e.kind == Kind::Sample && e.t0.abs_diff(mid) < 10_000).filter(free).min_by_key(|e| e.t0.abs_diff(mid)).map(|e| e.name)
        };
        let (what, d) = match counted.into_iter().max_by_key(|c| c.1).map(|c| (c.0, "sampled")).or_else(|| nearest().map(|id| (id, "nearest sample"))) {
            Some((id, how)) => (format!("{} ({how})", sample_label(run.name(id))), sample_domain(run.name(id))),
            None if run.thread(thread).starts_with("thread ") => ("game code (no sample near)".to_string(), Domain::Game),
            None => ("not recorded (code without spans)".to_string(), Domain::Kernel),
        };
        push(&mut steps, thread, what, d, before, t, None);
        t = before;
    }
    steps
}

/// The path's steps added up by thread and what: (thread, what, domain, µs), longest first.
pub fn path_sum(run: &Run, steps: &[Step]) -> Vec<(String, String, Domain, u64)> {
    let mut by: BTreeMap<(String, String, Domain), u64> = BTreeMap::new();
    for s in steps {
        *by.entry((pool(&run.thread(s.thread)).to_string(), s.what.clone(), s.domain)).or_default() += s.t1 - s.t0;
    }
    let mut out: Vec<(String, String, Domain, u64)> = by.into_iter().map(|((t, w, d), us)| (t, w, d, us)).collect();
    out.sort_by(|a, b| b.3.cmp(&a.3));
    out
}

/// The refusal recorded on the stall's thread as its wait began: the reading step, what is in flight, the sizes.
fn refusal(run: &Run, events: &[Event], stall: &Event) -> Option<String> {
    events
        .iter()
        .filter(|r| r.kind == Kind::Refused && r.thread == stall.thread && r.t0 + 2000 >= stall.t0 && r.t0 <= stall.t0 + 1000)
        .min_by_key(|r| r.t0.abs_diff(stall.t0))
        .map(|r| {
            let (copy, read) = (r.b >> 32, r.b & 0xffff_ffff);
            if r.a == 0 {
                run.name(r.name).to_string()
            } else {
                format!("{} (copy of {copy} bytes to 0x{:x}; the step reads {read} bytes)", run.name(r.name), r.a)
            }
        })
}

/// Declared writes: (start, end, shaders name id), sorted by start.
fn declarations(events: &[Event]) -> Vec<(u64, u64, u32)> {
    let mut d: Vec<(u64, u64, u32)> = events.iter().filter(|e| e.kind == Kind::Declare).map(|e| (e.a, e.a + e.b, e.name)).collect();
    d.sort_unstable();
    d
}

/// The shaders that declared writes covering `address`, most often first.
fn writers(run: &Run, decl: &[(u64, u64, u32)], address: u64) -> Vec<(String, u32)> {
    // ponytail: a linear walk over the declarations that begin before `address`; an interval tree if it is slow.
    let end = decl.partition_point(|d| d.0 <= address);
    let mut by: BTreeMap<u32, u32> = BTreeMap::new();
    for d in decl[..end].iter().filter(|d| d.1 > address) {
        *by.entry(d.2).or_default() += 1;
    }
    let mut out: Vec<(String, u32)> = by.into_iter().map(|(id, n)| (run.name(id).to_string(), n)).collect();
    out.sort_by(|a, b| b.1.cmp(&a.1));
    out
}

fn transfers(run: &Run, events: &[Event], decl: &[(u64, u64, u32)], kind: Kind) -> Vec<Transfer> {
    let mut by: BTreeMap<u64, Transfer> = BTreeMap::new();
    for e in events.iter().filter(|e| e.kind == kind) {
        let t = by.entry(e.a).or_insert_with(|| Transfer { address: e.a, bytes: 0, times: 0, took_us: 0, by: Vec::new() });
        t.bytes += e.b;
        t.times += 1;
        t.took_us += e.dur;
    }
    let mut out: Vec<Transfer> = by.into_values().collect();
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    if kind == Kind::Landed {
        for t in &mut out {
            t.by = writers(run, decl, t.address);
        }
    }
    out
}

/// Frames before the selected one that "usual" is the median of.
pub const BEFORE: usize = 60;

fn domain(kind: Kind) -> Option<Domain> {
    Some(match kind {
        Kind::Span | Kind::Calls => Domain::Layer,
        Kind::Wait | Kind::Poll => Domain::Wait,
        Kind::Kernel => Domain::Kernel,
        _ => return None,
    })
}

pub fn label(run: &Run, e: &Event) -> String {
    let name = run.name(e.name);
    // A named wait object (a static lock or condition of the layer) says what is waited for.
    let on = || {
        let o = run.object(e.a);
        if o.starts_with("0x") { String::new() } else { format!(" on {o}") }
    };
    match e.kind {
        Kind::Calls => "the game's command-list calls (translated)".into(),
        Kind::Wait if e.b != 0 => format!("wait for the GPU: {name}"),
        Kind::Wait => format!("wait{}: {name}", on()),
        Kind::Poll => "asks a fence again and again".into(),
        Kind::Kernel => format!("Windows: {name}"),
        _ => name.to_string(),
    }
}

/// Merges siblings of the same name; children first.
fn merge(nodes: Vec<Node>) -> Vec<Node> {
    let mut by: BTreeMap<(String, Domain), Node> = BTreeMap::new();
    for mut n in nodes {
        n.children = merge(std::mem::take(&mut n.children));
        match by.get_mut(&(n.name.clone(), n.domain)) {
            Some(have) => {
                have.total_us += n.total_us;
                have.self_us += n.self_us;
                have.calls += n.calls;
                have.children.extend(n.children);
                have.children = merge(std::mem::take(&mut have.children));
            }
            None => {
                by.insert((n.name.clone(), n.domain), n);
            }
        }
    }
    let mut out: Vec<Node> = by.into_values().collect();
    out.sort_by(|a, b| b.total_us.cmp(&a.total_us));
    out
}

/// The threads of the window `[from, to)` out of `events`, busiest first.
fn threads(run: &Run, events: &[Event], from: u64, to: u64) -> Vec<ThreadTree> {
    let mut per_thread: BTreeMap<u32, Vec<&Event>> = BTreeMap::new();
    for e in events.iter().filter(|e| e.t0 < to && e.t0 + e.dur.max(1) > from) {
        per_thread.entry(e.thread).or_default().push(e);
    }
    let mut out = Vec::new();
    for (tid, evs) in per_thread {
        let mut steps: Vec<&Event> = evs.iter().copied().filter(|e| domain(e.kind).is_some()).collect();
        steps.sort_by(|a, b| a.t0.cmp(&b.t0).then(b.dur.cmp(&a.dur)));
        let samples: Vec<&Event> = evs.iter().copied().filter(|e| e.kind == Kind::Sample).collect();
        // A sample stands for an even share of the frame (the sampler goes round its threads).
        let each = (to - from) / (samples.len().max(1) as u64);
        // Each sample in the innermost step around it on this thread (None: in none).
        let mut in_step: BTreeMap<Option<usize>, Vec<u32>> = BTreeMap::new();
        for s in &samples {
            let inner = steps.iter().enumerate().filter(|(_, e)| e.t0 <= s.t0 && s.t0 <= e.t0 + e.dur).max_by_key(|(_, e)| e.t0).map(|(i, _)| i);
            in_step.entry(inner).or_default().push(s.name);
        }
        let mut roots: Vec<Node> = Vec::new();
        let mut open: Vec<(u64, Node, usize)> = Vec::new();
        let close = |open: &mut Vec<(u64, Node, usize)>, roots: &mut Vec<Node>, in_step: &BTreeMap<Option<usize>, Vec<u32>>| {
            let (_, mut done, i) = open.pop().unwrap();
            let inner: u64 = done.children.iter().map(|c| c.total_us).sum();
            done.self_us = done.total_us.saturating_sub(inner);
            // Its own time, split among the code the samples saw in it.
            if let Some(names) = in_step.get(&Some(i)) {
                let code = code_nodes(run, names, each);
                let sampled: u64 = code.iter().map(|c| c.total_us).sum();
                done.self_us = done.self_us.saturating_sub(sampled);
                done.children.extend(code);
            }
            match open.last_mut() {
                Some(parent) => parent.1.children.push(done),
                None => roots.push(done),
            }
        };
        for (i, e) in steps.iter().enumerate() {
            let d = domain(e.kind).unwrap();
            let (t0, t1) = (e.t0.max(from), (e.t0 + e.dur).min(to));
            while open.last().is_some_and(|o| o.0 <= t0) {
                close(&mut open, &mut roots, &in_step);
            }
            let node = Node { name: label(run, e), id: e.name, domain: d, total_us: t1.saturating_sub(t0), self_us: 0, calls: 1, children: Vec::new() };
            open.push((t1, node, i));
        }
        while !open.is_empty() {
            close(&mut open, &mut roots, &in_step);
        }
        // Top level: what is waiting and what is not (waits inside work count as the work's children).
        let wait_us: u64 = roots.iter().filter(|r| r.domain == Domain::Wait).map(|r| r.total_us).sum();
        let work_us: u64 = roots.iter().filter(|r| r.domain != Domain::Wait).map(|r| r.total_us).sum();
        // A thread whose samples are mostly code without the layer's symbols is the game's.
        let with_lines = samples.iter().filter(|s| run.name(s.name).contains(LINE)).count();
        let game = !samples.is_empty() && with_lines * 2 < samples.len();
        if let Some(names) = in_step.get(&None) {
            let children = code_nodes(run, names, each);
            let what = if game { "where this game thread was" } else { "outside the recorded steps" };
            roots.push(Node {
                name: format!("{what} ({} samples)", names.len()),
                id: u32::MAX,
                domain: if game { Domain::Game } else { Domain::Layer },
                total_us: children.iter().map(|c| c.total_us).sum(),
                self_us: 0,
                calls: names.len() as u32,
                children,
            });
        }
        if roots.is_empty() {
            continue;
        }
        // The game code a game thread ran (its samples outside Windows' waiting calls).
        let game_us: u64 = if game { samples.iter().filter(|s| sample_domain(run.name(s.name)) == Domain::Game).count() as u64 * each } else { 0 };
        out.push(ThreadTree { tid, name: run.thread(tid), game, work_us, wait_us, game_us, roots: merge(roots) });
    }
    out.sort_by(|a, b| b.work_us.cmp(&a.work_us));
    out
}

/// Between a sampled function and its source line in a sample's name (the viewer puts it there when the
/// symbols have lines).
pub const LINE: char = '\u{1f}';

/// Samples (names) as code: one node a function, its lines under it, each sample worth `each` µs.
fn code_nodes(run: &Run, names: &[u32], each: u64) -> Vec<Node> {
    let mut by: BTreeMap<String, (u32, BTreeMap<String, u32>, u32)> = BTreeMap::new();
    for &id in names {
        let full = run.name(id);
        let (func, line) = full.split_once(LINE).map_or((full, None), |(f, l)| (f, Some(l)));
        let f = by.entry(func.to_string()).or_insert((0, BTreeMap::new(), id));
        f.0 += 1;
        if let Some(l) = line {
            *f.1.entry(l.to_string()).or_default() += 1;
        }
    }
    let mut out: Vec<Node> = by
        .into_iter()
        .map(|(func, (n, lines, id))| {
            let domain = if in_windows(&func) { Domain::Wait } else if lines.is_empty() { Domain::Game } else { Domain::Layer };
            let mut children: Vec<Node> = lines
                .into_iter()
                .map(|(l, k)| Node { name: format!("line {l}"), id, domain, total_us: each * u64::from(k), self_us: each * u64::from(k), calls: k, children: Vec::new() })
                .collect();
            children.sort_by(|a, b| b.total_us.cmp(&a.total_us));
            let name = if domain == Domain::Layer { format!("code: {func}") } else { sample_label(&func) };
            Node { name, id, domain, total_us: each * u64::from(n), self_us: if children.is_empty() { each * u64::from(n) } else { 0 }, calls: n, children }
        })
        .collect();
    out.sort_by(|a, b| b.total_us.cmp(&a.total_us));
    out
}

/// A thread's name for comparing frames: pools like `worker-3` taken as one; unnamed threads apart.
fn pool(name: &str) -> &str {
    match name.rsplit_once('-') {
        Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => name,
    }
}

/// Whether a thread does real work in the frame (its waits matter then; an idle pool's do not).
fn working(t: &ThreadTree, frame_us: u64) -> bool {
    (t.work_us + t.game_us) * 4 >= frame_us
}

/// A sample in Windows' own code (its waiting calls and the like) is waiting, not the game's work.
pub fn in_windows(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["ntdll", "kernelbase", "kernel32", "win32u", "user32"].iter().any(|m| lower.starts_with(m))
}

fn sample_domain(name: &str) -> Domain {
    if in_windows(name) {
        Domain::Wait
    } else if name.contains(LINE) {
        Domain::Layer
    } else {
        Domain::Game
    }
}

/// A sample's name for people: Windows' waiting code, the layer's code with its line, or the game's code.
fn sample_label(name: &str) -> String {
    match name.split_once(LINE) {
        Some((func, line)) => format!("code: {func} ({line})"),
        None if in_windows(name) => format!("in Windows (waiting): {name}"),
        None => format!("game code: {name}"),
    }
}

/// Every node's total by "thread / outer / inner", leaving out idle threads' waits and the samples' group.
fn flat(trees: &[ThreadTree], frame_us: u64) -> BTreeMap<(String, Domain), u64> {
    fn walk(prefix: &str, nodes: &[Node], waits: bool, out: &mut BTreeMap<(String, Domain), u64>) {
        for n in nodes {
            if n.domain == Domain::Wait && !waits {
                continue;
            }
            let key = if n.id == u32::MAX { prefix.to_string() } else { format!("{prefix} / {}", n.name) };
            if n.id != u32::MAX {
                *out.entry((key.clone(), n.domain)).or_default() += n.total_us;
            }
            walk(&key, &n.children, waits, out);
        }
    }
    let mut out = BTreeMap::new();
    for t in trees {
        walk(pool(&t.name), &t.roots, working(t, frame_us), &mut out);
    }
    out
}

/// Frame `i` of `run`, with the comparison to the frames before it.
pub fn frame(run: &mut Run, i: usize) -> Option<Frame> {
    frame_against(run, i, BEFORE)
}

/// [`frame`] compared with the `before` frames ahead of it (0: none, for going over a whole run quickly).
pub fn frame_against(run: &mut Run, i: usize, before: usize) -> Option<Frame> {
    let (from, to) = run.window(i)?;
    let first = i.saturating_sub(before).max(1);
    let (start, _) = run.window(first)?;
    let all = run.events_between(start, to);
    let run = &*run;
    let trees = threads(run, &all, from, to);
    let frame_us = to - from;
    let this = flat(&trees, frame_us);
    let earlier: Vec<BTreeMap<(String, Domain), u64>> = (first..i)
        .filter_map(|j| run.window(j))
        .map(|(f, t)| flat(&threads(run, &all, f, t), t - f))
        .collect();
    let mut grew: Vec<Grew> = this
        .into_iter()
        .map(|((path, domain), now_us)| {
            let mut was: Vec<u64> = earlier.iter().map(|m| m.get(&(path.clone(), domain)).copied().unwrap_or(0)).collect();
            was.sort_unstable();
            Grew { path, domain, now_us, was_us: was.get(was.len() / 2).copied().unwrap_or(0) }
        })
        .filter(|g| g.now_us > g.was_us + 100)
        .collect();
    grew.sort_by(|a, b| (b.now_us - b.was_us).cmp(&(a.now_us - a.was_us)));

    // Self time over all threads, idle threads' waits left out.
    let mut selfs: BTreeMap<(String, Domain), SelfRow> = BTreeMap::new();
    fn walk(n: &Node, waits: bool, tid: u32, selfs: &mut BTreeMap<(String, Domain), (SelfRow, std::collections::BTreeSet<u32>)>) {
        if n.domain == Domain::Wait && !waits {
            return;
        }
        if n.id != u32::MAX {
            let row = selfs.entry((n.name.clone(), n.domain)).or_insert_with(|| {
                (SelfRow { name: n.name.clone(), id: n.id, domain: n.domain, self_us: 0, calls: 0, threads: 0 }, Default::default())
            });
            row.0.self_us += n.self_us;
            row.0.calls += n.calls;
            row.1.insert(tid);
        }
        for c in &n.children {
            walk(c, waits, tid, selfs);
        }
    }
    let mut with_threads = BTreeMap::new();
    for t in &trees {
        for r in &t.roots {
            walk(r, working(t, frame_us), t.tid, &mut with_threads);
        }
    }
    for (k, (mut row, tids)) in with_threads {
        row.threads = tids.len();
        selfs.insert(k, row);
    }
    let mut by_self: Vec<SelfRow> = selfs.into_values().collect();
    by_self.sort_by(|a, b| b.self_us.cmp(&a.self_us));

    // Copy-back causality: the frame's transfers and stalls, and who declared the writes behind them (the
    // declarations of the frames before count: work is declared when prepared and lands frames later).
    let decl = declarations(&all);
    let path = critical_path(run, &all, from, to);
    let events: Vec<Event> = all.into_iter().filter(|e| e.t0 < to && e.t0 + e.dur.max(1) > from).collect();
    let copy_back = transfers(run, &events, &decl, Kind::Landed);
    let uploads = transfers(run, &events, &decl, Kind::Uploaded);
    let mut stalls: Vec<Stall> = events
        .iter()
        .filter(|e| e.kind == Kind::Blame)
        .map(|e| Stall {
            took_us: e.dur,
            read_at: e.a,
            waits_for: e.b,
            why: run.name(e.name).to_string(),
            thread: run.thread(e.thread),
            by: if e.b != 0 { writers(run, &decl, e.b) } else { writers(run, &decl, e.a) },
            detail: refusal(run, &events, e),
        })
        .collect();
    stalls.sort_by(|a, b| b.took_us.cmp(&a.took_us));
    Some(Frame { index: i, from, to, events, threads: trees, grew, by_self, copy_back, uploads, stalls, path })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nests_merges_and_leaves_idle_waits_out() {
        let dir = std::env::temp_dir().join(format!("xprof-detail-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut run = Run::create(dir.clone()).unwrap();
        run.take(r#"{"hello":{"app":"x","frame":"frame.ms","parts":"split","target_fps":30,"series":[{"key":"frame.ms","label":"F","unit":"ms"}]}}"#, None);
        for (i, q) in [0u64, 1000, 2000].iter().enumerate() {
            run.take(&format!(r#"{{"f":[{i},0,{q},1.0]}}"#), None);
        }
        // Frame 2 is [1000, 2000): a working thread 1 and an idle thread 2.
        let events = [
            r#"["Span",1,1100,500,"submit",0,0,null]"#,
            r#"["Span",1,1150,100,"refresh",0,0,null]"#,
            r#"["Span",1,1300,100,"refresh",0,0,null]"#,
            r#"["Wait",1,1450,100,"WaitForSingleObject",0,0,null]"#,
            r#"["Span",1,1700,200,"submit",0,0,null]"#,
            r#"["Wait",2,1000,1000,"WaitOnAddress",0,0,null]"#,
            r#"["Span",1,100,800,"submit",0,0,null]"#,
        ];
        run.take(&format!(r#"{{"e":[{}],"lost":0}}"#, events.join(",")), None);
        let f = frame(&mut run, 2).unwrap();
        let submit = &f.threads[0].roots[0];
        assert_eq!((submit.name.as_str(), submit.total_us, submit.calls, submit.self_us), ("submit", 700, 2, 400));
        assert_eq!(submit.children[0].name, "refresh");
        assert_eq!(submit.children[1].name, "wait: WaitForSingleObject");
        assert_eq!(f.threads.len(), 2);
        // Against frame 1 (submit 800): nothing of thread 1 grew but the refreshes; the idle thread's wait is left out.
        assert!(f.grew.iter().any(|g| g.path == "thread 1 / submit / refresh"));
        assert!(!f.grew.iter().any(|g| g.path.contains("WaitOnAddress")));
        assert_eq!(f.by_self[0].name, "submit");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn copy_back_names_the_shaders_that_declared_it() {
        let dir = std::env::temp_dir().join(format!("xprof-causes-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut run = Run::create(dir.clone()).unwrap();
        run.take(r#"{"hello":{"app":"x","frame":"frame.ms","parts":"split","target_fps":30,"series":[{"key":"frame.ms","label":"F","unit":"ms"}]}}"#, None);
        for (i, q) in [0u64, 1000, 2000].iter().enumerate() {
            run.take(&format!(r#"{{"f":[{i},0,{q},1.0]}}"#), None);
        }
        // Declared in frame 1, landed and waited for in frame 2.
        let events = [
            r#"["Declare",1,500,0,"aaaa+bbbb",4096,8192,null]"#,
            r#"["Declare",1,600,0,"cccc",100000,64,null]"#,
            r#"["Landed",3,1200,300,"copy-back",4096,65536,null]"#,
            r#"["Landed",3,1600,100,"copy-back",4096,1000,null]"#,
            r#"["Uploaded",1,1300,0,"sent to the GPU",100000,512,null]"#,
            r#"["Blame",1,1400,250,"game memory read (a fill)",8000,4096,null]"#,
            r#"["Refused",1,1399,0,"a buffer copy reads what the copy writes; work in flight writes the copy's source",8000,17592186044928,null]"#,
        ];
        run.take(&format!(r#"{{"e":[{}],"lost":0}}"#, events.join(",")), None);
        let f = frame(&mut run, 2).unwrap();
        let t = &f.copy_back[0];
        assert_eq!((t.address, t.bytes, t.times, t.took_us), (4096, 66536, 2, 400));
        assert_eq!(t.by, vec![("aaaa+bbbb".to_string(), 1)]);
        assert_eq!(f.uploads[0].bytes, 512);
        let s = &f.stalls[0];
        assert_eq!((s.took_us, s.read_at, s.why.as_str()), (250, 8000, "game memory read (a fill)"));
        assert_eq!(s.by[0].0, "aaaa+bbbb");
        assert_eq!(
            s.detail.as_deref(),
            Some("a buffer copy reads what the copy writes; work in flight writes the copy's source (copy of 4096 bytes to 0x1f40; the step reads 512 bytes)")
        );
        std::fs::remove_dir_all(dir).ok();
    }
}

/// The sender crate's own output (`xprof-sender`), as a game using it sends it, taken apart by xprof.
#[cfg(test)]
mod sender_tests {
    use super::*;
    use std::io::BufRead;
    use xprof_sender as sender;

    #[test]
    fn the_sender_crate_gives_a_critical_path() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = sender::Config::new("demo", 60.0, vec![sender::Series::new("frame.ms", "Frame time", "ms")])
            .addr(listener.local_addr().unwrap().to_string())
            .enabled(true)
            .spans(true)
            .sampling(0, 0);
        assert!(sender::start(config));
        let (stream, _) = listener.accept().unwrap();
        static FRAME_DONE: u8 = 0;
        sender::frame(&[16.0]);
        for _ in 0..2 {
            // The presenting thread waits for a worker that renders, then presents.
            let worker = std::thread::spawn(|| {
                let _s = sender::span("render");
                std::thread::sleep(std::time::Duration::from_millis(8));
                drop(_s);
                sender::wake(sender::addr(&FRAME_DONE));
            });
            {
                // (the wait inside a step of its own, as engines do)
                let _s = sender::span("record");
                let _w = sender::wait(sender::addr(&FRAME_DONE));
                worker.join().unwrap();
            }
            let _p = sender::span("present");
            std::thread::sleep(std::time::Duration::from_millis(1));
            drop(_p);
            sender::frame(&[10.0]);
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
        stream.set_read_timeout(Some(std::time::Duration::from_millis(300))).unwrap();
        let dir = std::env::temp_dir().join(format!("xprof-sender-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut run = Run::create(dir.clone()).unwrap();
        for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
            run.take(&line, None);
        }
        assert_eq!(run.hello.app, "demo");
        assert_eq!(run.t.len(), 3, "three presents");
        let f = frame(&mut run, 2).expect("frame 2 taken apart");
        // (newest first; between the recorded steps, microseconds of code nobody recorded)
        // ("record" after the wait shows only when the step ended a microsecond or more after the wait did)
        let path: Vec<&str> = f.path.iter().map(|s| s.what.as_str()).filter(|w| !w.starts_with("game code") && *w != "record").collect();
        assert_eq!(path, ["present", "wait: wait", "render"], "{path:?}");
        let present = f.path.iter().find(|s| s.what == "present").unwrap();
        let render = f.path.iter().find(|s| s.what == "render").unwrap();
        assert_ne!(render.thread, present.thread, "through the wake to the worker's thread");
        let wait = f.path.iter().find(|s| s.what == "wait: wait").unwrap();
        assert_eq!(wait.woken_by, Some(render.thread));
        std::fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn follows_the_waker_back_to_the_gpu() {
        let dir = std::env::temp_dir().join(format!("xprof-path-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut run = Run::create(dir.clone()).unwrap();
        run.take(r#"{"hello":{"app":"x","frame":"frame.ms","parts":"split","target_fps":30,"series":[{"key":"frame.ms","label":"F","unit":"ms"}]}}"#, None);
        for (i, q) in [0u64, 1000, 2000].iter().enumerate() {
            run.take(&format!(r#"{{"f":[{i},0,{q},1.0]}}"#), None);
        }
        // Thread 1 (presents) waits on 77 until thread 2 releases it; thread 2 first waits for the GPU, then lands.
        let events = [
            r#"["Wait",1,1100,800,"WaitOnAddress",77,0,null]"#,
            r#"["Span",1,1900,100,"present",0,0,null]"#,
            r#"["Frame",1,2000,0,"present",0,0,null]"#,
            r#"["Wait",2,1000,300,"WaitForSingleObject",9,5,null]"#,
            r#"["Span",2,1300,590,"landing",0,0,null]"#,
            r#"["Wake",2,1890,0,"WakeByAddressSingle",77,0,null]"#,
            r#"["Span",3,1000,1000,"busy but not on the path",0,0,null]"#,
        ];
        run.take(&format!(r#"{{"e":[{}],"lost":0}}"#, events.join(",")), None);
        let f = frame(&mut run, 2).unwrap();
        let steps: Vec<(u32, &str, u64, u64)> = f.path.iter().map(|s| (s.thread, s.what.as_str(), s.t0, s.t1)).collect();
        assert_eq!(
            steps,
            vec![
                (1, "present", 1900, 2000),
                (1, "wait: WaitOnAddress", 1890, 1900),
                (2, "landing", 1300, 1890),
                (2, "wait for the GPU: WaitForSingleObject", 1000, 1300),
            ]
        );
        assert_eq!(f.path[1].woken_by, Some(2));
        assert_eq!(f.path.iter().map(|s| s.t1 - s.t0).sum::<u64>(), 1000, "every microsecond of the frame once");
        assert!(!f.path.iter().any(|s| s.thread == 3));
        let e = f.events.iter().find(|e| e.kind == Kind::Wait && e.thread == 1).unwrap();
        assert_eq!(waker(&f.events, e), Some((2, 1890)));
        assert_eq!(spent(&run, &f.events, 2, 1100, 1890), "landing", "the GPU wait before it overlaps less");
        std::fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod code_tests {
    use super::*;

    #[test]
    fn samples_inside_a_step_are_its_code() {
        let dir = std::env::temp_dir().join(format!("xprof-code-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut run = Run::create(dir.clone()).unwrap();
        run.take(r#"{"hello":{"app":"x","frame":"frame.ms","parts":"split","target_fps":30,"series":[{"key":"frame.ms","label":"F","unit":"ms"}]}}"#, None);
        for (i, q) in [0u64, 1000, 2000].iter().enumerate() {
            run.take(&format!(r#"{{"f":[{i},0,{q},1.0]}}"#), None);
        }
        // Three samples in "submit" (two in refresh's line 12, one in hash), one outside any step.
        let events = [
            r#"["Span",1,1100,800,"submit",0,0,null]"#,
            r#"["Sample",1,1200,0,"render::shadow::refresh\u001fshadow.rs:12",0,0,null]"#,
            r#"["Sample",1,1300,0,"render::shadow::refresh\u001fshadow.rs:12",0,0,null]"#,
            r#"["Sample",1,1400,0,"render::shadow::hash\u001fshadow.rs:40",0,0,null]"#,
            r#"["Sample",1,1950,0,"render::host::idle\u001fhost.rs:7",0,0,null]"#,
        ];
        run.take(&format!(r#"{{"e":[{}],"lost":0}}"#, events.join(",")), None);
        let f = frame(&mut run, 2).unwrap();
        let t = &f.threads[0];
        assert!(!t.game, "samples with lines are the layer's code");
        let submit = t.roots.iter().find(|n| n.name == "submit").unwrap();
        // Each sample is worth 1000 / 4 = 250 µs.
        assert_eq!(submit.children[0].name, "code: render::shadow::refresh");
        assert_eq!(submit.children[0].total_us, 500);
        assert_eq!(submit.children[0].children[0].name, "line shadow.rs:12");
        assert_eq!(submit.self_us, 800 - 750, "its own time less what the samples explain");
        assert!(t.roots.iter().any(|n| n.name.starts_with("outside the recorded steps")));
        std::fs::remove_dir_all(dir).ok();
    }
}
