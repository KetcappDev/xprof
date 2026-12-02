//! What to fix first, over a run: everything that lies on the frames' critical paths, added up per frame, and the
//! stall causes, each with what removing it could save a frame and where it is in the code.

use crate::detail::{self, Domain, LINE};
use crate::live::{Kind, Run};
use std::collections::BTreeMap;

pub struct Opportunity {
    /// "function", "step" or "stall cause".
    pub kind: &'static str,
    pub what: String,
    /// The thread (pool) it runs on, or the code that refuses (stalls).
    pub place: String,
    pub domain: Domain,
    /// Milliseconds a frame it is worth: time on the critical path (functions, steps), or how much slower the
    /// frames with it are (stall causes, an estimate).
    pub ms_per_frame: f64,
    /// Frames it was in.
    pub frames: usize,
    /// The hottest source line (functions), or what collided (stalls).
    pub note: String,
}

pub struct Report {
    /// Frames slower than the goal, the ones looked at.
    pub frames: usize,
    /// Frames at the goal (or faster), left out.
    pub at_goal: usize,
    pub mean_frame_ms: f64,
    pub items: Vec<Opportunity>,
    /// Frames this long or longer are spikes.
    pub spike_ms: f64,
    pub spike_frames: Vec<usize>,
    pub spikes: Vec<Spike>,
}

/// Frames `from..to` of `run`.
pub fn analyze(run: &mut Run, from: usize, to: usize) -> Report {
    let frame_ms = run.col(&run.hello.frame).cloned().unwrap_or_default();
    let ms_of = |i: usize| frame_ms.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
    // (place, what) -> (µs on paths, frames, domain); functions -> (µs, frames, lines).
    let mut steps: BTreeMap<(String, String), (u64, usize, Domain)> = BTreeMap::new();
    let mut funcs: BTreeMap<(String, String), (f64, usize, BTreeMap<String, f64>)> = BTreeMap::new();
    // Stall causes: frames with each (and their frame times); frames without any stall.
    // (why, refusing code) -> frames with it, and how often each collision detail came.
    let mut causes: BTreeMap<(String, String), (Vec<usize>, BTreeMap<String, usize>)> = BTreeMap::new();
    let mut clean: Vec<f64> = Vec::new();
    let mut frames = 0;
    let mut total_ms = 0.0;
    // A frame at the goal has nothing to win: its spare time is the pacing wait (the game sleeping to its next
    // tick), which would otherwise top the list.
    let goal = if run.hello.target_fps > 0.0 { 1000.0 / run.hello.target_fps * 1.1 } else { 0.0 };
    let mut at_goal = 0;
    // Each looked-at frame's path, summed by (place, what): for the spikes, against the frames that are not.
    let mut per_frame: Vec<(usize, BTreeMap<(String, String), (u64, Domain)>)> = Vec::new();
    for i in from.max(1)..to.min(run.t.len()) {
        if ms_of(i) <= goal {
            at_goal += 1;
            continue;
        }
        let Some(f) = detail::frame_against(run, i, 0) else { continue };
        frames += 1;
        total_ms += ms_of(i);
        let mut seen_steps = std::collections::BTreeSet::new();
        let mut seen_funcs = std::collections::BTreeSet::new();
        let mut this: BTreeMap<(String, String), (u64, Domain)> = BTreeMap::new();
        for s in &f.path {
            let place = pool(&run.thread(s.thread));
            let us = s.t1 - s.t0;
            let key = (place.clone(), s.what.clone());
            this.entry(key.clone()).or_insert((0, s.domain)).0 += us;
            let e = steps.entry(key.clone()).or_insert((0, 0, s.domain));
            e.0 += us;
            if seen_steps.insert(key) {
                e.1 += 1;
            }
            // The step's time among the code the samples saw on its thread while it ran.
            if s.domain == Domain::Wait {
                continue;
            }
            let sampled: Vec<&str> = f
                .events
                .iter()
                .filter(|e| e.kind == Kind::Sample && e.thread == s.thread && e.t0 >= s.t0 && e.t0 < s.t1)
                .map(|e| run.name(e.name))
                .filter(|n| n.contains(LINE))
                .collect();
            if sampled.is_empty() {
                continue;
            }
            let share = us as f64 / sampled.len() as f64;
            for name in sampled {
                let (func, line) = name.split_once(LINE).unwrap_or((name, ""));
                let key = (place.clone(), func.to_string());
                let e = funcs.entry(key.clone()).or_insert((0.0, 0, BTreeMap::new()));
                e.0 += share;
                *e.2.entry(line.to_string()).or_default() += share;
                if seen_funcs.insert(key) {
                    e.1 += 1;
                }
            }
        }
        per_frame.push((i, this));
        if f.stalls.is_empty() {
            clean.push(ms_of(i));
        }
        for s in &f.stalls {
            let detail = s.detail.clone().unwrap_or_default();
            // The refusing code, when the layer recorded it (" @ function (file:line)" at the end).
            let place = detail.rsplit_once(" @ ").map_or(String::new(), |(_, at)| at.to_string());
            let e = causes.entry((s.why.clone(), place)).or_default();
            if e.0.last() != Some(&i) {
                e.0.push(i);
            }
            *e.1.entry(detail).or_default() += 1;
        }
    }
    let n = frames.max(1) as f64;
    let mut items: Vec<Opportunity> = Vec::new();
    for ((place, what), (us, k, domain)) in steps {
        items.push(Opportunity { kind: "step", what, place, domain, ms_per_frame: us as f64 / 1000.0 / n, frames: k, note: String::new() });
    }
    for ((place, func), (us, k, lines)) in funcs {
        let hottest = lines.iter().max_by(|a, b| a.1.total_cmp(b.1)).map(|(l, us)| format!("{l} ({:.0}% of it)", us / lines.values().sum::<f64>().max(1e-9) * 100.0));
        items.push(Opportunity {
            kind: "function",
            what: func,
            place,
            domain: Domain::Layer,
            ms_per_frame: us / 1000.0 / n,
            frames: k,
            note: hottest.unwrap_or_default(),
        });
    }
    // A stall cause is worth how much slower its frames are than frames without any stall, as often as it comes.
    let clean_mean = clean.iter().sum::<f64>() / clean.len().max(1) as f64;
    for ((why, place), (with, details)) in causes {
        let mean = with.iter().map(|&i| ms_of(i)).sum::<f64>() / with.len() as f64;
        let collided = details.iter().max_by_key(|d| d.1).map(|d| d.0.clone()).unwrap_or_default();
        items.push(Opportunity {
            kind: "stall cause",
            what: why,
            place,
            domain: Domain::Wait,
            ms_per_frame: if clean.is_empty() { 0.0 } else { (mean - clean_mean).max(0.0) * with.len() as f64 / n },
            frames: with.len(),
            note: if details.len() > 1 { format!("{collided} (and {} other kinds)", details.len() - 1) } else { collided },
        });
    }
    items.sort_by(|a, b| b.ms_per_frame.total_cmp(&a.ms_per_frame));
    let (spike_ms, spike_frames, spikes) = spikes(&per_frame, &ms_of);
    Report { frames, at_goal, mean_frame_ms: total_ms / n, items, spike_ms, spike_frames, spikes }
}

/// What a spike has that other slow frames do not: each step's time on a spike's path above its mean on the
/// paths of the slow frames that are not spikes.
pub struct Spike {
    pub what: String,
    pub place: String,
    pub domain: Domain,
    /// Milliseconds it adds to a spike, over all spikes (0 where it added nothing).
    pub extra_ms: f64,
    /// Spikes it added 1 ms or more to.
    pub spikes: usize,
    /// The spike it added most to, and how much.
    pub worst: (usize, f64),
}

/// A spike: a frame of 100 ms or more and at least twice the median looked-at frame. Returns that threshold, the
/// spikes, and what they have that the rest do not, most first.
#[allow(clippy::type_complexity)]
fn spikes(per_frame: &[(usize, BTreeMap<(String, String), (u64, Domain)>)], ms_of: &dyn Fn(usize) -> f64) -> (f64, Vec<usize>, Vec<Spike>) {
    let mut sorted: Vec<f64> = per_frame.iter().map(|f| ms_of(f.0)).collect();
    sorted.sort_by(f64::total_cmp);
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    let line = (2.0 * median).max(100.0);
    let (hot, rest): (Vec<_>, Vec<_>) = per_frame.iter().partition(|f| ms_of(f.0) >= line);
    // The usual: mean µs a frame on the paths of the rest.
    let mut usual: BTreeMap<&(String, String), f64> = BTreeMap::new();
    for (_, steps) in &rest {
        for (k, (us, _)) in steps {
            *usual.entry(k).or_default() += *us as f64 / rest.len().max(1) as f64;
        }
    }
    let mut by: BTreeMap<&(String, String), Spike> = BTreeMap::new();
    for (i, steps) in &hot {
        for (k, (us, domain)) in steps {
            let extra = (*us as f64 - usual.get(k).copied().unwrap_or(0.0)) / 1000.0;
            if extra <= 0.0 {
                continue;
            }
            let s = by.entry(k).or_insert_with(|| Spike { what: k.1.clone(), place: k.0.clone(), domain: *domain, extra_ms: 0.0, spikes: 0, worst: (*i, 0.0) });
            s.extra_ms += extra / hot.len() as f64;
            if extra >= 1.0 {
                s.spikes += 1;
            }
            if extra > s.worst.1 {
                s.worst = (*i, extra);
            }
        }
    }
    let mut out: Vec<Spike> = by.into_values().filter(|s| s.spikes > 0).collect();
    out.sort_by(|a, b| b.extra_ms.total_cmp(&a.extra_ms));
    (line, hot.iter().map(|f| f.0).collect(), out)
}

fn pool(name: &str) -> String {
    // The game's unnamed threads are one pool too (their ids differ from run to run).
    if name.strip_prefix("thread ").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
        return "game threads".into();
    }
    match name.rsplit_once('-') {
        Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base.to_string(),
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spike_is_what_the_rest_do_not_have() {
        let step = |what: &str, ms: u64| ((String::from("t"), what.to_string()), (ms * 1000, Domain::Layer));
        // Ten 50 ms frames (40 in "work", 10 in "map"), one of 300 ms where "map" took 260.
        let mut frames: Vec<(usize, BTreeMap<(String, String), (u64, Domain)>)> =
            (0..10).map(|i| (i, BTreeMap::from([step("work", 40), step("map", 10)]))).collect();
        frames.push((10, BTreeMap::from([step("work", 40), step("map", 260)])));
        let ms = |i: usize| if i == 10 { 300.0 } else { 50.0 };
        let (line, hot, causes) = spikes(&frames, &ms);
        assert_eq!(line, 100.0);
        assert_eq!(hot, vec![10]);
        assert_eq!(causes.len(), 1, "work is as usual");
        assert_eq!(causes[0].what, "map");
        assert!((causes[0].extra_ms - 250.0).abs() < 0.01);
        assert_eq!(causes[0].worst.0, 10);
    }

    #[test]
    fn ranks_what_lies_on_the_path() {
        let dir = std::env::temp_dir().join(format!("xprof-opps-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut run = Run::create(dir.clone()).unwrap();
        run.take(r#"{"hello":{"app":"x","frame":"frame.ms","parts":"split","target_fps":30,"series":[{"key":"frame.ms","label":"F","unit":"ms"}]}}"#, None);
        for (i, q) in [0u64, 1000, 2000, 3000].iter().enumerate() {
            run.take(&format!(r#"{{"f":[{i},0,{q},50.0]}}"#), None);
        }
        // Two frames: thread 1 presents after "submit", in which most samples are in refresh.
        let mut events = Vec::new();
        for start in [1000u64, 2000] {
            events.push(format!(r#"["Span",1,{},900,"submit",0,0,null]"#, start + 50));
            events.push(format!(r#"["Frame",1,{},0,"present",0,0,null]"#, start + 1000));
            for k in 0..3 {
                events.push(format!(r#"["Sample",1,{},0,"v::refresh\u001fshadow.rs:12",0,0,null]"#, start + 100 + k * 100));
            }
            events.push(format!(r#"["Sample",1,{},0,"v::hash\u001fshadow.rs:40",0,0,null]"#, start + 600));
        }
        run.take(&format!(r#"{{"e":[{}],"lost":0}}"#, events.join(",")), None);
        let r = analyze(&mut run, 2, 4);
        assert_eq!(r.frames, 2);
        let top_fn = r.items.iter().find(|o| o.kind == "function").unwrap();
        assert_eq!(top_fn.what, "v::refresh");
        assert!(top_fn.note.starts_with("shadow.rs:12"), "{}", top_fn.note);
        // 900 µs of submit on each path, 3 of its 4 samples in refresh.
        assert!((top_fn.ms_per_frame - 0.675).abs() < 0.01, "{}", top_fn.ms_per_frame);
        assert!(r.items.iter().any(|o| o.kind == "step" && o.what == "submit"));
        std::fs::remove_dir_all(dir).ok();
    }
}
