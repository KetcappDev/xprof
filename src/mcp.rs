//! `xprof mcp`: an MCP server (JSON-RPC 2.0 over stdin/stdout, one message a line) for agents. Its tools read the
//! saved runs, the live one included (it is saved as it comes and re-read when it grew): what a run looked like,
//! its slowest frames, any frame taken apart as the window shows it, what caused the stalls across a run, and two
//! runs side by side (did a switch help).

use crate::detail::{self, Domain, Node};
use crate::live::{Run, med_p95, runs_dir, saved, xprof_dir};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};

fn r2(x: f64) -> Value {
    if x.is_finite() { json!((x * 100.0).round() / 100.0) } else { Value::Null }
}

fn ms(us: u64) -> Value {
    r2(us as f64 / 1000.0)
}

/// The game launch_game started, while this server records it (no xprof window open).
static RECORDING: std::sync::LazyLock<crate::live::Shared> = std::sync::LazyLock::new(Default::default);

/// Loaded runs, kept while their files stay the same size (the live one grows: read again then).
#[derive(Default)]
struct Runs(HashMap<String, (u64, Run)>);

impl Runs {
    fn get(&mut self, name: Option<&str>) -> Result<&mut Run, String> {
        let dir = match name.filter(|n| !n.is_empty() && *n != "latest") {
            Some(n) => runs_dir().join(n),
            None => saved().first().map(|r| r.0.clone()).ok_or("no saved runs yet")?,
        };
        let key = dir.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let size = ["frames.jsonl", "events.bin"].iter().filter_map(|f| std::fs::metadata(dir.join(f)).ok()).map(|m| m.len()).sum();
        if self.0.get(&key).is_none_or(|(s, _)| *s != size) {
            let run = Run::load(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            self.0.insert(key.clone(), (size, run));
        }
        Ok(&mut self.0.get_mut(&key).unwrap().1)
    }
}

fn tools() -> Value {
    let run = json!({"type": "string", "description": "Run name from list_runs (a folder name); 'latest' or omitted: the newest."});
    let frame = json!({"type": "integer", "description": "Frame index (as in the window: frames since xprof connected)."});
    json!([
        {"name": "list_runs", "description": "Saved runs, newest first (the live run too, as it grows): name, size, frames, app, profile, switches.",
         "inputSchema": {"type": "object", "properties": {"limit": {"type": "integer"}}}},
        {"name": "run_summary", "description": "How a run went: fps, frame-time median/p95/p99, share of frames over 100 ms, every layer counter's mean and median, memory, the switches it ran with. Skips the first `skip` frames (loading, default 60).",
         "inputSchema": {"type": "object", "properties": {"run": run, "skip": {"type": "integer"}}}},
        {"name": "slow_frames", "description": "The slowest frames of a run (or of frames from..to): frame index, ms, the usual ms before it, and the layer counters that grew most. Use the index with get_frame.",
         "inputSchema": {"type": "object", "properties": {"run": run, "limit": {"type": "integer"}, "from": {"type": "integer"}, "to": {"type": "integer"}}}},
        {"name": "get_frame", "description": "One frame taken apart, as the window's tabs: overview (counters vs usual, longest stall), path (critical path: what the frame's time really went to; only work on it can shorten the frame), grew (what took longer than the 60 frames before), hierarchy (per thread, what ran inside what), by_self (own time summed over threads), transfers (stalls with their cause in detail, copy-back per buffer with the shaders that wrote it, uploads). Needs a run recorded with the Diagnostics build and XPROF_SPANS=1 for all but overview.",
         "inputSchema": {"type": "object", "required": ["frame"], "properties": {"run": run, "frame": frame,
            "sections": {"type": "array", "items": {"type": "string", "enum": ["overview", "path", "grew", "hierarchy", "by_self", "transfers"]}, "description": "Default: overview, path, transfers."},
            "limit": {"type": "integer", "description": "Rows per list (default 20)."}, "depth": {"type": "integer", "description": "Hierarchy depth (default 3)."}}}},
        {"name": "slowest_near", "description": "The slowest frame within `radius` frames of `frame` (as the window's button), taken apart like get_frame.",
         "inputSchema": {"type": "object", "required": ["frame"], "properties": {"run": run, "frame": frame, "radius": {"type": "integer"}, "sections": {"type": "array", "items": {"type": "string"}}}}},
        {"name": "stall_breakdown", "description": "Across a run (or frames from..to): the stalls grouped by reason and detail (what collided), with total ms, count, frames and share of all frame time; frames with and without a stall; the critical paths' most common steps. Goes over every frame: seconds for a long run.",
         "inputSchema": {"type": "object", "properties": {"run": run, "from": {"type": "integer"}, "to": {"type": "integer"}}}},
        {"name": "opportunities", "description": "What to fix first over a run (or frames from..to): functions (with their hottest source line), steps and stall causes, ranked by milliseconds a frame each is worth (time on the critical path; for stall causes, how much slower frames with it are, an estimate), with where in the code. Only frames slower than the goal count. Also `spikes`: frames of 100 ms or more and twice the median, and the steps that add the most to them above the other slow frames, with the worst frame of each (use with get_frame). Goes over every frame: seconds for a long run.",
         "inputSchema": {"type": "object", "properties": {"run": run, "from": {"type": "integer"}, "to": {"type": "integer"}, "kind": {"type": "string", "enum": ["function", "step", "stall cause"]}, "limit": {"type": "integer"}}}},
        {"name": "list_stubs", "description": "Functions the game called that the layer does not implement (imports and runtime methods), with call counts; and the run's streaming totals (DirectStorage requests, MB written, worker time, texture decompression).",
         "inputSchema": {"type": "object", "properties": {"run": run}}},
        {"name": "capture_frame", "description": "Asks the game launch_game started (Diagnostics build) to capture its next whole frame: every draw and dispatch in order with its pipeline, shaders, render targets and every view it reads (with what the slot showed), and the other operations (copies, waits, dropped draws). A screenshot is taken as it comes. Then get_capture.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "get_capture", "description": "A captured frame (default: the run's newest). Findings first: what was not drawn as on the original hardware, with the operations and shaders: views read through a stand-in (the grey 1x1 texture for one not there yet: flat grey materials; a null view: black textures), dropped draws (missing things), wave64 programs approximate on 32-lane waves (blocky/tiled areas; after check_waves). Then the operations: filter with `find` (shader hash, pipeline, target id, format, 'DROPPED') or `finding` (index into findings); `op` gives one operation in full. Also the passes (runs of draws into one target) and the screenshot's path.",
         "inputSchema": {"type": "object", "properties": {"run": run, "frame": {"type": "integer"}, "find": {"type": "string"}, "finding": {"type": "integer"}, "op": {"type": "integer"}, "limit": {"type": "integer"}}}},
        {"name": "trace_pixel", "description": "Asks the game launch_game started (Diagnostics build) to capture its next frame with the history of one pixel: after every draw and dispatch, what each texture it wrote holds at that spot (textures of the screen's shape only). x, y: 0..1 across and down the screen (as on a screenshot); aspect: the screen's width over height (default 16/9). Then get_capture: its `pixel` section lists the draws that changed the pixel and the one where it went black.",
         "inputSchema": {"type": "object", "required": ["x", "y"], "properties": {"x": {"type": "number"}, "y": {"type": "number"}, "aspect": {"type": "number"}}}},
        {"name": "check_waves", "description": "Asks the game launch_game started to work out how each wave64 compute program runs on this GPU's 32-lane waves (it translates them again in the background). Then list_shaders shows a wave64 verdict per shader: exact, APPROXIMATE (some lanes give other results than on the original hardware: blocky or tiled artifacts, often 8x8 tiles) or refused (its dispatches dropped), with the route and why.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "list_shaders", "description": "The run's shaders as the fallback radar: failed translations (with the error), wave64 programs that run approximately or not at all on 32-lane waves (after check_waves), and shaders whose draws were dropped first, then the rest; and the draws dropped over the run by reason.",
         "inputSchema": {"type": "object", "properties": {"run": run, "failed_only": {"type": "boolean"}, "limit": {"type": "integer"}}}},
        {"name": "shader_code", "description": "A shader's original program as AMD SP3 assembly, as saved with the run (it is saved when someone opened it in the window while the run was live).",
         "inputSchema": {"type": "object", "required": ["hash"], "properties": {"run": run, "hash": {"type": "string"}}}},
        {"name": "compare_runs", "description": "Two runs side by side (A/B: did a switch help): switches only in A / only in B, fps, median, p95, frames over 100 ms, every counter's mean, Windows' counters (GPU busy, the game's VRAM and GPU memory spilled into RAM, paging, CPU), and with_stalls (slower) the stall breakdown of both. Screenshots with the same label in both runs are compared: share of pixels that changed, brightness of each, and a picture of the differences (a PNG you can open) for each.",
         "inputSchema": {"type": "object", "required": ["a", "b"], "properties": {"a": run, "b": run, "with_stalls": {"type": "boolean"}, "skip": {"type": "integer"}}}},
        {"name": "launch_game", "description": "Starts the game for a new run (xprof records it: the window if open, else this server). Give the layer's exe, its arguments (e.g. [\"run\", \"C:\\\\game\\\\game.exe\", \"--execute\"]), the working folder, and the switches (VAR=value, as text or a settings file with one a line and # comments). Optional: seconds to stop it after, and shots_at: seconds of the run at which to take screenshots (labelled at-<s>s; the same seconds in two runs make them comparable with compare_runs). The game's window must stay visible for shots. Then game_status; the run's name is there once it connected. Do the same twice with one switch changed for an A/B.",
         "inputSchema": {"type": "object", "required": ["exe"], "properties": {
            "exe": {"type": "string"}, "args": {"type": "array", "items": {"type": "string"}}, "cwd": {"type": "string"},
            "switches": {"type": "string", "description": "VAR=value pairs, space or line separated"},
            "switches_file": {"type": "string", "description": "A file of VAR=value lines (# comments); switches given above win"},
            "spans": {"type": "boolean", "description": "XPROF_SPANS=1: inside each frame (Diagnostics builds); default true"},
            "seconds": {"type": "number"}, "shots_at": {"type": "array", "items": {"type": "number"}}}}},
        {"name": "game_status", "description": "The game started with launch_game: running or how it ended, its run, seconds since it connected, the scripted shots taken, and the last lines of its output.",
         "inputSchema": {"type": "object", "properties": {"lines": {"type": "integer", "description": "output lines to include (default 20)"}}}},
        {"name": "stop_game", "description": "Stops the game started with launch_game (its run stays saved).",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "screenshot", "description": "A screenshot of the live game now, kept with its run under the label (default: seconds into the run). Returns the PNG's path (you can open it).",
         "inputSchema": {"type": "object", "properties": {"label": {"type": "string"}}}}
    ])
}

/// Serves until stdin closes.
pub fn serve() {
    let mut runs = Runs::default();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue }; // a notification: nothing to answer
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match msg.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => Ok(json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "xprof", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Profiling data of a D3D12 renderer or translation layer (frames, the layer's counters, spans, waits, stalls, copy-back). Start with list_runs and run_summary; slow_frames then get_frame for single frames; stall_breakdown for a run's causes; compare_runs for A/B of switches (with screenshots). To make runs yourself: launch_game (switches, seconds, shots_at), game_status, screenshot, stop_game. For a picture that is wrong (black or grey textures, blocky areas): check_waves, capture_frame or trace_pixel, get_capture."
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                Ok(match call(&mut runs, name, &args) {
                    Ok(v) => json!({"content": [{"type": "text", "text": v.to_string()}]}),
                    Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
                })
            }
            m => Err(json!({"code": -32601, "message": format!("no method {m}")})),
        };
        let reply = match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
}

fn int(args: &Value, k: &str) -> Option<usize> {
    args.get(k).and_then(Value::as_u64).map(|v| v as usize)
}

fn call(runs: &mut Runs, name: &str, args: &Value) -> Result<Value, String> {
    let run_name = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    match name {
        "list_runs" => Ok(Value::Array(
            saved()
                .into_iter()
                .take(int(args, "limit").unwrap_or(20))
                .map(|(p, mb)| {
                    let hello = first_hello(&p);
                    json!({
                        "run": p.file_name().map(|f| f.to_string_lossy().into_owned()),
                        "mb": r2(mb),
                        "app": hello.get("app"),
                        "profile": hello.get("meta").and_then(|m| m.get("Profile")),
                        "switches": hello.get("meta").and_then(|m| m.get("Switches")),
                    })
                })
                .collect(),
        )),
        "run_summary" => {
            let run = runs.get(run_name("run").as_deref())?;
            Ok(summary(run, int(args, "skip").unwrap_or(detail::BEFORE)))
        }
        "slow_frames" => {
            let run = runs.get(run_name("run").as_deref())?;
            Ok(slow(run, int(args, "limit").unwrap_or(10), int(args, "from"), int(args, "to")))
        }
        "get_frame" | "slowest_near" => {
            let run = runs.get(run_name("run").as_deref())?;
            let mut i = int(args, "frame").ok_or("frame is required")?;
            if name == "slowest_near" {
                let r = int(args, "radius").unwrap_or(50);
                let c = run.col(&run.hello.frame).ok_or("no frame times")?;
                i = (i.saturating_sub(r).max(1)..(i + r).min(c.len())).max_by(|&a, &b| c[a].total_cmp(&c[b])).ok_or("no frames there")?;
            }
            if i == 0 || i >= run.t.len() {
                return Err(format!("frame {i} is not in the run (1..{})", run.t.len().saturating_sub(1)));
            }
            let sections: Vec<String> = args
                .get("sections")
                .and_then(Value::as_array)
                .map(|s| s.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_else(|| ["overview", "path", "transfers"].map(String::from).to_vec());
            Ok(frame(run, i, &sections, int(args, "limit").unwrap_or(20), int(args, "depth").unwrap_or(3)))
        }
        "stall_breakdown" => {
            let run = runs.get(run_name("run").as_deref())?;
            Ok(stalls(run, int(args, "from"), int(args, "to")))
        }
        "compare_runs" => {
            let skip = int(args, "skip").unwrap_or(detail::BEFORE);
            let with = args.get("with_stalls").and_then(Value::as_bool).unwrap_or(false);
            let (a, b) = (run_name("a").ok_or("a is required")?, run_name("b").ok_or("b is required")?);
            let sa = {
                let r = runs.get(Some(&a))?;
                (summary(r, skip), with.then(|| stalls(r, Some(skip), None)), switches(r))
            };
            let sb = {
                let r = runs.get(Some(&b))?;
                (summary(r, skip), with.then(|| stalls(r, Some(skip), None)), switches(r))
            };
            Ok(json!({
                "switches_only_in_a": sa.2.iter().filter(|s| !sb.2.contains(s)).collect::<Vec<_>>(),
                "switches_only_in_b": sb.2.iter().filter(|s| !sa.2.contains(s)).collect::<Vec<_>>(),
                "a": {"summary": sa.0, "stalls": sa.1},
                "b": {"summary": sb.0, "stalls": sb.1},
                "shots": compare_shots(&a, &b),
            }))
        }
        "launch_game" => {
            let mut switches = Vec::new();
            if let Some(f) = args.get("switches_file").and_then(Value::as_str) {
                switches = crate::launch::parse_switches(&std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?);
            }
            switches.extend(crate::launch::parse_switches(args.get("switches").and_then(Value::as_str).unwrap_or("")));
            if args.get("spans").and_then(Value::as_bool).unwrap_or(true) {
                switches.push(("XPROF_SPANS".into(), "1".into()));
            }
            // Someone has to record it: the window if it is open (it holds the port), else this server.
            if crate::live::listen(RECORDING.clone(), || {}).is_ok() {
                eprintln!("xprof mcp: recording the game itself (no xprof window is open)");
            }
            let strings = |k: &str| args.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let msg = crate::launch::start(crate::launch::Launch {
                exe: args.get("exe").and_then(Value::as_str).ok_or("exe is required")?.to_string(),
                args: strings("args"),
                cwd: args.get("cwd").and_then(Value::as_str).map(str::to_string),
                switches,
                seconds: args.get("seconds").and_then(Value::as_f64),
                shots_at: args.get("shots_at").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default(),
            })?;
            Ok(json!({"started": msg, "next": "game_status until it shows the run, then run_summary / compare_runs on it"}))
        }
        "game_status" => {
            let guard = crate::launch::GAME.lock().unwrap();
            let g = guard.as_ref().ok_or("no game was started with launch_game")?;
            let lines = int(args, "lines").unwrap_or(20);
            let text = std::fs::read(&g.log).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            let all: Vec<&str> = text.lines().collect();
            Ok(json!({
                "pid": g.pid,
                "running": g.exit.is_none(),
                "exit": g.exit,
                "seconds_since_launch": r2(g.started.elapsed().as_secs_f64()),
                "run": g.run.as_ref().and_then(|r| r.file_name()).map(|f| f.to_string_lossy().into_owned()),
                "seconds_of_run": g.run_started.map(|t| r2(t.elapsed().as_secs_f64())),
                "shots": g.shots,
                "output": g.log,
                "last_output": all[all.len().saturating_sub(lines)..].join("\n"),
            }))
        }
        "stop_game" => Ok(json!(crate::launch::stop()?)),
        "screenshot" => {
            // The launched game's run, else the newest run (the live one).
            let launched = crate::launch::GAME.lock().unwrap().as_ref().and_then(|g| Some((g.run.clone()?, g.run_started?, g.pid)));
            let (dir, label, fallback) = match launched {
                Some((dir, t0, pid)) => (dir, format!("{:.0}s", t0.elapsed().as_secs_f64()), Some(pid)),
                None => {
                    let dir = saved().first().map(|r| r.0.clone()).ok_or("no run yet")?;
                    let n = crate::shots::list(&dir).len();
                    (dir, format!("shot-{}", n + 1), None)
                }
            };
            let pid = crate::launch::run_pid(&dir).or(fallback).ok_or("the run has no game process")?;
            let label = args.get("label").and_then(Value::as_str).map(str::to_string).unwrap_or(label);
            let path = crate::shots::take(&dir, pid, &label)?;
            Ok(json!({"run": dir.file_name().map(|f| f.to_string_lossy().into_owned()), "label": crate::shots::clean(&label), "path": path}))
        }
        "opportunities" => {
            let run = runs.get(run_name("run").as_deref())?;
            let (from, to) = (int(args, "from").unwrap_or(detail::BEFORE), int(args, "to").unwrap_or(run.t.len()));
            let kind = args.get("kind").and_then(Value::as_str);
            let r = crate::opportunities::analyze(run, from, to);
            Ok(json!({
                "frames_slower_than_goal": r.frames, "frames_at_goal_left_out": r.at_goal, "mean_frame_ms": r2(r.mean_frame_ms),
                "items": r.items.iter().filter(|o| kind.is_none_or(|k| o.kind == k)).take(int(args, "limit").unwrap_or(40)).map(|o| json!({
                    "kind": o.kind, "what": o.what, "where": o.place, "domain": o.domain.label(), "ms_per_frame": r2(o.ms_per_frame),
                    "pct_of_frame": r2(o.ms_per_frame / r.mean_frame_ms.max(1e-9) * 100.0), "in_frames": o.frames, "detail": o.note})).collect::<Vec<_>>(),
                "spikes": {
                    "threshold_ms": r2(r.spike_ms), "frames": r.spike_frames.len(), "frame_indices": r.spike_frames.iter().take(50).collect::<Vec<_>>(),
                    "causes": r.spikes.iter().take(int(args, "limit").unwrap_or(40)).map(|s| json!({
                        "what": s.what, "where": s.place, "domain": s.domain.label(), "extra_ms_per_spike": r2(s.extra_ms),
                        "in_spikes": s.spikes, "worst_frame": s.worst.0, "worst_extra_ms": r2(s.worst.1)})).collect::<Vec<_>>(),
                },
            }))
        }
        "list_stubs" => {
            let run = runs.get(run_name("run").as_deref())?;
            let mut stubs: Vec<(&String, &u64)> = run.stubs.iter().collect();
            stubs.sort_by(|a, b| b.1.cmp(a.1));
            let sum = |key: &str| run.col(key).map(|c| r2(c.iter().copied().filter(|v| v.is_finite()).sum::<f64>()));
            Ok(json!({
                "unimplemented_calls": stubs.iter().map(|(n, c)| json!({"function": n, "calls": c})).collect::<Vec<_>>(),
                "streaming": {"requests": sum("storage.requests"), "mb_written": sum("storage.read"), "worker_ms": sum("storage.busy"), "unpacked_mb": sum("storage.unpacked"), "unpacking_worker_ms": sum("storage.unpacked busy"), "seconds": r2(run.t.last().copied().unwrap_or(0.0))},
            }))
        }
        "list_shaders" => {
            let run = runs.get(run_name("run").as_deref())?;
            let failed_only = args.get("failed_only").and_then(Value::as_bool).unwrap_or(false);
            let drops = |hash: &str| run.dropped.iter().filter(|(why, _)| why.contains(hash)).map(|(_, n)| *n).sum::<u64>();
            let wave = |h: &str| run.waves.get(h).map(|w| w.verdict());
            let mut list: Vec<(&String, &crate::live::ShaderInfo, u64)> = run
                .shaders
                .iter()
                .map(|(h, s)| (h, s, drops(h)))
                .filter(|(h, s, d)| !failed_only || s.state == "failed" || *d > 0 || wave(h).is_some_and(|v| v != "exact"))
                .collect();
            let rank = |h: &str| match wave(h) {
                Some("refused") => 0,
                Some("APPROXIMATE") => 1,
                _ => 2,
            };
            list.sort_by_key(|(h, s, d)| (s.state != "failed", rank(h), std::cmp::Reverse(*d), (*h).clone()));
            let mut dropped: Vec<(&String, &u64)> = run.dropped.iter().collect();
            dropped.sort_by(|a, b| b.1.cmp(a.1));
            let verdicts = |v: &str| run.waves.values().filter(|w| w.verdict() == v).count();
            Ok(json!({
                "shaders": run.shaders.len(),
                "failed": run.shaders.values().filter(|s| s.state == "failed").count(),
                "wave64_programs": if run.waves.is_empty() && run.waves_done.is_none() {
                    json!("not checked: check_waves (a game launch_game started), or Shaders > Check wave64 programs in the window")
                } else {
                    json!({"checked": run.waves.len(), "finished": run.waves_done.is_some(), "exact": verdicts("exact"), "approximate": verdicts("APPROXIMATE"), "refused": verdicts("refused")})
                },
                "dropped_by_reason": dropped.iter().take(30).map(|(w, n)| json!({"why": w, "draws": n})).collect::<Vec<_>>(),
                "list": list.iter().take(int(args, "limit").unwrap_or(50)).map(|(h, s, d)| json!({
                    "hash": h, "stage": s.stage, "state": s.state, "error": s.error, "dropped_draws": d, "translated_bytes": s.bytes,
                    "code_saved": run.disasm.contains_key(*h),
                    "wave64": run.waves.get(*h).map(|w| json!({"verdict": w.verdict(), "route": w.route, "how": w.how, "rewrites": w.rewrites, "error": w.error})),
                })).collect::<Vec<_>>(),
            }))
        }
        "capture_frame" => {
            let mut guard = RECORDING.lock().unwrap();
            let run = guard.as_mut().filter(|r| r.live).ok_or("no game this server records (an xprof window records it: there, Frame capture > Capture next frame)")?;
            if !run.command("capture") {
                return Err("the game did not take the command".into());
            }
            Ok(json!({"asked": run.name, "next": "get_capture in a second or two (the next whole frame; Diagnostics builds only)"}))
        }
        "trace_pixel" => {
            let u = args.get("x").and_then(Value::as_f64).ok_or("x is required (0..1 across the screen)")?;
            let v = args.get("y").and_then(Value::as_f64).ok_or("y is required (0..1 down the screen)")?;
            let aspect = args.get("aspect").and_then(Value::as_f64).unwrap_or(16.0 / 9.0);
            let mut guard = RECORDING.lock().unwrap();
            let run = guard.as_mut().filter(|r| r.live).ok_or("no game this server records (an xprof window records it: there, Frame capture > click the picture > Trace this pixel)")?;
            if !run.command(&format!("capture_pixel {u:.5} {v:.5} {aspect:.5}")) {
                return Err("the game did not take the command".into());
            }
            Ok(json!({"asked": run.name, "next": "get_capture in a few seconds: its pixel section is the history (it comes after the capture, once the card has run it)"}))
        }
        "get_capture" => {
            let run = runs.get(run_name("run").as_deref())?;
            let all = crate::capture::list(&run.dir);
            let (n, path) = match int(args, "frame") {
                Some(f) => all.iter().find(|c| c.0 == f as u64).cloned().ok_or(format!("no capture of frame {f}"))?,
                None => all.last().cloned().ok_or_else(|| run.capture_error.clone().unwrap_or("no frame captured in this run: capture_frame first".into()))?,
            };
            let c = crate::capture::load(&path)?;
            let approximate: BTreeMap<String, &'static str> =
                run.waves.iter().filter(|(_, w)| w.verdict() != "exact").map(|(h, w)| (h.clone(), w.verdict())).collect();
            let findings = crate::capture::findings(&c, &approximate);
            let draw = |i: usize, d: &crate::capture::Draw| {
                json!({"op": i, "kind": d.kind, "pipeline": d.pipeline, "state": d.state,
                    "targets": d.targets.iter().map(|t| format!("{} {}", t.id, t.text())).collect::<Vec<_>>(),
                    "depth": d.depth.as_ref().map(|t| format!("{} {}", t.id, t.text())), "viewport": d.viewport, "shaders": d.shaders,
                    "wave64": d.shaders.iter().filter_map(|h| run.waves.get(h).map(|w| json!({"shader": h, "verdict": w.verdict()}))).collect::<Vec<_>>(),
                    "reads": d.reads.iter().map(|r| json!({"slot": r.slot, "shader": r.shader, "texture": r.texture.as_ref().map(|t| format!("{} {}", t.id, t.text())), "view": r.what, "stand_in": r.stand_in})).collect::<Vec<_>>()})
            };
            let limit = int(args, "limit").unwrap_or(40);
            let mut out = json!({
                "run": run.name, "frame": n, "file": path,
                "screenshot": run.dir.join("shots").join(format!("capture-{n}.png")),
                "operations": c.ops.len(), "draws_and_dispatches": c.ops.iter().filter(|o| o.draw.is_some()).count(),
                "findings": findings.iter().map(|f| json!({"what": f.what, "looks_like": f.looks, "operations": f.ops.len(), "first_ops": f.ops.iter().take(10).collect::<Vec<_>>(), "shaders": f.shaders})).collect::<Vec<_>>(),
                "wave64_checked": !run.waves.is_empty(),
            });
            if let Some(p) = crate::capture::load_pixels(&run.dir, n) {
                let steps = crate::capture::history(&p);
                out["pixel"] = json!({
                    "x": p.u, "y": p.v, "history_full": p.full,
                    "went_black_at_op": steps.iter().find(|s| s.went_black).map(|s| s.value.op),
                    "changes": steps.iter().filter(|s| s.changed).take(limit.max(60)).map(|s| {
                        let v = s.value;
                        json!({"op": v.op, "kind": c.ops.get(v.op).and_then(|o| o.draw.as_ref()).map(|d| d.kind.clone()),
                            "texture": format!("{} {}x{} {}", v.texture, v.w, v.h, crate::capture::format_name(v.format)), "at": [v.x, v.y],
                            "value": v.channels(), "went_black": s.went_black})
                    }).collect::<Vec<_>>(),
                });
            }
            if let Some(i) = int(args, "op") {
                let op = c.ops.get(i).ok_or(format!("no operation {i} (0..{})", c.ops.len()))?;
                out["op"] = match &op.draw {
                    Some(d) => draw(i, d),
                    None => json!({"op": i, "list": op.list, "text": op.text}),
                };
            } else {
                let find = args.get("find").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                let finding = int(args, "finding").and_then(|k| findings.get(k));
                let matches: Vec<usize> = (0..c.ops.len())
                    .filter(|i| finding.is_none_or(|f| f.ops.contains(i)))
                    .filter(|&i| find.is_empty() || serde_json::to_string(&op_json(&c.ops[i])).unwrap_or_default().to_ascii_lowercase().contains(&find))
                    .collect();
                out["matching"] = json!(matches.len());
                out["ops"] = Value::Array(matches.iter().take(limit).map(|&i| match &c.ops[i].draw {
                    Some(d) => draw(i, d),
                    None => op_json(&c.ops[i]),
                }).collect());
                out["passes"] = Value::Array(crate::capture::passes(&c).iter().take(limit).map(|(a, b, t)| json!({"ops": [a, b], "into": t})).collect());
            }
            Ok(out)
        }
        "check_waves" => {
            let mut guard = RECORDING.lock().unwrap();
            let run = guard.as_mut().filter(|r| r.live).ok_or("no game this server records (an xprof window records it: there, Shaders > Check wave64 programs)")?;
            if !run.command("waves") {
                return Err("the game did not take the command".into());
            }
            Ok(json!({"asked": run.name, "next": "list_shaders (failed_only: true) shows each verdict as it comes; wave64_programs.finished when done"}))
        }
        "shader_code" => {
            let run = runs.get(run_name("run").as_deref())?;
            let hash = args.get("hash").and_then(Value::as_str).ok_or("hash is required")?;
            run.disasm.get(hash).map(|t| json!({"hash": hash, "sp3": t})).ok_or_else(|| format!("no code saved for {hash} (open it in the window while the run is live)"))
        }
        _ => Err(format!("no tool {name}")),
    }
}

/// The shots both runs have (by label), compared; the pictures of the differences go to
/// `%LOCALAPPDATA%\xprof\compare\<a>__<b>\`.
fn compare_shots(a: &str, b: &str) -> Value {
    let (da, db) = (runs_dir().join(a), runs_dir().join(b));
    let out = xprof_dir().join("compare").join(format!("{a}__{b}"));
    let theirs = crate::shots::list(&db);
    Value::Array(
        crate::shots::list(&da)
            .into_iter()
            .filter_map(|(label, pa)| Some((label.clone(), pa, theirs.iter().find(|(l, _)| *l == label)?.1.clone())))
            .map(|(label, pa, pb)| {
                let (ia, ib) = match (crate::shots::load(&pa), crate::shots::load(&pb)) {
                    (Ok(x), Ok(y)) => (x, y),
                    (Err(e), _) | (_, Err(e)) => return json!({"label": label, "error": e}),
                };
                let (ba, bb) = (crate::shots::brightness(&ia), crate::shots::brightness(&ib));
                let mut v = json!({"label": label, "a": pa, "b": pb,
                    "brightness_a": r2(ba.0), "brightness_b": r2(bb.0), "near_white_pct_a": r2(ba.1), "near_white_pct_b": r2(bb.1)});
                match crate::shots::diff(&ia, &ib) {
                    Some(d) => {
                        let path = out.join(format!("{label}.png"));
                        let saved = std::fs::create_dir_all(&out).map_err(|e| e.to_string()).and_then(|_| crate::shots::save(&path, &d.image));
                        v["changed_pct"] = r2(d.changed_pct);
                        v["mean_difference"] = r2(d.mean);
                        v["differences_picture"] = if saved.is_ok() { json!(path) } else { Value::Null };
                    }
                    None => v["error"] = json!(format!("sizes differ: {}x{} and {}x{}", ia.w, ia.h, ib.w, ib.h)),
                }
                v
            })
            .collect(),
    )
}

fn first_hello(dir: &std::path::Path) -> Value {
    std::fs::File::open(dir.join("frames.jsonl"))
        .ok()
        .and_then(|f| std::io::BufReader::new(f).lines().next()?.ok())
        .and_then(|l| serde_json::from_str::<Value>(&l).ok())
        .and_then(|v| v.get("hello").cloned())
        .unwrap_or(Value::Null)
}

pub(crate) fn switches(run: &Run) -> Vec<String> {
    run.hello.meta.get("Switches").map(|s| s.split_whitespace().map(str::to_string).collect()).unwrap_or_default()
}

pub(crate) fn summary(run: &Run, skip: usize) -> Value {
    let n = run.t.len();
    let from = skip.min(n);
    let Some(frame) = run.col(&run.hello.frame) else { return json!({"frames": n}) };
    let mut f: Vec<f64> = frame[from..].iter().copied().filter(|v| v.is_finite()).collect();
    f.sort_by(f64::total_cmp);
    let at = |q: f64| f.get(((f.len().max(1) - 1) as f64 * q).round() as usize).copied().unwrap_or(f64::NAN);
    let mean = f.iter().sum::<f64>() / f.len().max(1) as f64;
    let counters: BTreeMap<String, Value> = run
        .hello
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let col = &run.cols[i][from..];
            let v: Vec<f64> = col.iter().copied().filter(|x| x.is_finite()).collect();
            let mean = if v.is_empty() { f64::NAN } else { v.iter().sum::<f64>() / v.len() as f64 };
            let med = med_p95(v.iter().copied()).map_or(f64::NAN, |m| m.0);
            (format!("{} [{}] ({})", s.label, s.key, s.unit), json!({"mean": r2(mean), "median": r2(med)}))
        })
        .collect();
    let last = run.mem.last();
    // Windows' counters over the analysed part (the samples from that frame's time on).
    let t0 = run.t.get(from).copied().unwrap_or(0.0);
    let system: BTreeMap<String, Value> = crate::sys::KEYS
        .iter()
        .enumerate()
        .map(|(i, (key, label, unit))| {
            let v: Vec<f64> = run.sys.iter().filter(|s| s[0] >= t0).map(|s| s[i + 1]).filter(|x| x.is_finite()).collect();
            let mean = if v.is_empty() { f64::NAN } else { v.iter().sum::<f64>() / v.len() as f64 };
            let med = med_p95(v.iter().copied()).map_or(f64::NAN, |m| m.0);
            let max = v.iter().copied().fold(f64::NAN, f64::max);
            (format!("{label} [{key}] ({unit})"), json!({"mean": r2(mean), "median": r2(med), "max": r2(max)}))
        })
        .collect();
    json!({
        "run": run.name, "app": run.hello.app, "live": run.live, "frames": n, "analysed_from_frame": from,
        "seconds": r2(run.t.last().copied().unwrap_or(0.0)),
        "fps": r2(1000.0 / mean), "frame_ms": {"mean": r2(mean), "median": r2(at(0.5)), "p95": r2(at(0.95)), "p99": r2(at(0.99)), "max": r2(at(1.0))},
        "frames_over_100ms_pct": r2(100.0 * f.iter().filter(|&&x| x > 100.0).count() as f64 / f.len().max(1) as f64),
        "has_spans": run.has_events(),
        "memory_mb_last": last.map(|m| json!({"private": r2(m[1]), "working_set": r2(m[2]), "commit_left": r2(m[3])})),
        "meta": run.hello.meta,
        "counters": counters,
        "system": system,
        "shots": crate::shots::list(&run.dir).into_iter().map(|(label, path)| json!({"label": label, "path": path})).collect::<Vec<_>>(),
    })
}

fn slow(run: &Run, limit: usize, from: Option<usize>, to: Option<usize>) -> Value {
    let Some(c) = run.col(&run.hello.frame) else { return json!([]) };
    let (lo, hi) = (from.unwrap_or(detail::BEFORE).max(1), to.unwrap_or(c.len()).min(c.len()));
    let mut idx: Vec<usize> = (lo..hi).filter(|&i| c[i].is_finite()).collect();
    idx.sort_by(|&a, &b| c[b].total_cmp(&c[a]));
    Value::Array(
        idx.into_iter()
            .take(limit)
            .map(|i| {
                let usual = med_p95(c[i.saturating_sub(detail::BEFORE)..i].iter().copied()).map_or(f64::NAN, |m| m.0);
                json!({"frame": i, "game_frame": run.n[i], "ms": r2(c[i]), "usual_ms": r2(usual), "grew": counters_vs_usual(run, i, 5)})
            })
            .collect(),
    )
}

/// The layer's counters for frame `i` against the median of the frames before it, most grown first.
fn counters_vs_usual(run: &Run, i: usize, limit: usize) -> Value {
    let mut rows: Vec<(String, f64, f64)> = run
        .hello
        .series
        .iter()
        .enumerate()
        .filter(|(_, s)| s.key != run.hello.frame && !s.key.starts_with("vram."))
        .filter_map(|(c, s)| {
            let col = &run.cols[c];
            let was = med_p95(col[i.saturating_sub(detail::BEFORE)..i].iter().copied()).map_or(0.0, |m| m.0);
            col[i].is_finite().then(|| (format!("{} ({})", s.label, s.unit), col[i], was))
        })
        .collect();
    rows.sort_by(|a, b| (b.1 - b.2).total_cmp(&(a.1 - a.2)));
    Value::Array(rows.into_iter().take(limit).map(|(l, v, w)| json!({"counter": l, "value": r2(v), "usual": r2(w)})).collect())
}

fn node(n: &Node, depth: usize, limit: usize) -> Value {
    let mut v = json!({"what": n.name, "kind": n.domain.label(), "total_ms": ms(n.total_us), "self_ms": ms(n.self_us), "calls": n.calls});
    if depth > 1 && !n.children.is_empty() {
        v["children"] = Value::Array(n.children.iter().take(limit).map(|c| node(c, depth - 1, limit)).collect());
    }
    v
}

fn frame(run: &mut Run, i: usize, sections: &[String], limit: usize, depth: usize) -> Value {
    let frame_ms = run.col(&run.hello.frame).map_or(f64::NAN, |c| c[i]);
    let usual = run.col(&run.hello.frame).and_then(|c| med_p95(c[i.saturating_sub(detail::BEFORE)..i].iter().copied())).map_or(f64::NAN, |m| m.0);
    let mut out = json!({"run": run.name, "frame": i, "game_frame": run.n[i], "ms": r2(frame_ms), "usual_ms": r2(usual)});
    let want = |s: &str| sections.iter().any(|x| x == s);
    let f = if run.has_events() { detail::frame(run, i) } else { None };
    if want("overview") {
        out["counters_vs_usual"] = counters_vs_usual(run, i, 30);
    }
    let Some(f) = f else {
        out["note"] = json!("Nothing recorded inside this frame (the run needs the Diagnostics build with XPROF_SPANS=1).");
        return out;
    };
    let total = (f.to - f.from).max(1) as f64;
    let stall = |s: &detail::Stall| {
        json!({"waited_ms": ms(s.took_us), "thread": s.thread, "why": s.why, "what_collided": s.detail,
               "game_read_at": (s.read_at != 0).then(|| format!("0x{:x}", s.read_at)),
               "written_by_shaders": s.by.iter().map(|(n, c)| json!({"shaders": n, "times": c})).collect::<Vec<_>>()})
    };
    if want("overview") {
        out["longest_stall"] = f.stalls.first().map(stall).unwrap_or(Value::Null);
        out["critical_path_top"] = Value::Array(
            detail::path_sum(run, &f.path).iter().take(3).map(|(t, w, d, us)| json!({"thread": t, "what": w, "kind": d.label(), "ms": ms(*us), "pct": r2(*us as f64 / total * 100.0)})).collect(),
        );
    }
    if want("path") {
        out["critical_path"] = json!({
            "added_up": detail::path_sum(run, &f.path).iter().take(limit).map(|(t, w, d, us)| json!({"thread": t, "what": w, "kind": d.label(), "ms": ms(*us), "pct": r2(*us as f64 / total * 100.0)})).collect::<Vec<_>>(),
            "in_order": f.path.iter().rev().filter(|s| s.t1 - s.t0 >= 200).take(limit * 3).map(|s| json!({
                "at_ms": ms(s.t0 - f.from), "took_ms": ms(s.t1 - s.t0), "thread": run.thread(s.thread), "what": s.what,
                "released_by": s.woken_by.map(|b| run.thread(b))})).collect::<Vec<_>>(),
        });
    }
    if want("grew") {
        out["grew"] = Value::Array(
            f.grew.iter().take(limit).map(|g| json!({"path": g.path, "kind": g.domain.label(), "ms": ms(g.now_us), "usual_ms": ms(g.was_us)})).collect(),
        );
    }
    if want("hierarchy") {
        out["threads"] = Value::Array(
            f.threads.iter().take(limit.min(12)).map(|t| json!({
                "thread": t.name, "game_thread": t.game, "work_ms": ms(t.work_us), "game_code_ms": ms(t.game_us), "wait_ms": ms(t.wait_us),
                "tree": t.roots.iter().take(limit).map(|n| node(n, depth, limit)).collect::<Vec<_>>()})).collect(),
        );
    }
    if want("by_self") {
        out["by_self"] = Value::Array(
            f.by_self.iter().filter(|r| r.domain != Domain::Wait).take(limit).map(|r| json!({"what": r.name, "kind": r.domain.label(), "self_ms": ms(r.self_us), "calls": r.calls, "threads": r.threads})).collect(),
        );
    }
    if want("transfers") {
        let mb = |b: u64| r2(b as f64 / 1048576.0);
        out["stalls"] = Value::Array(f.stalls.iter().take(limit).map(stall).collect());
        out["copy_back"] = json!({
            "mb": mb(f.copy_back.iter().map(|t| t.bytes).sum()), "buffers": f.copy_back.len(),
            "top": f.copy_back.iter().take(limit).map(|t| json!({"address": format!("0x{:x}", t.address), "mb": mb(t.bytes), "times": t.times, "took_ms": ms(t.took_us),
                "written_by_shaders": t.by.iter().map(|(n, c)| json!({"shaders": n, "times": c})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        });
        out["uploaded"] = json!({"mb": mb(f.uploads.iter().map(|t| t.bytes).sum()), "buffers": f.uploads.len()});
    }
    out
}

fn stalls(run: &mut Run, from: Option<usize>, to: Option<usize>) -> Value {
    let n = run.t.len();
    let (lo, hi) = (from.unwrap_or(detail::BEFORE).max(1), to.unwrap_or(n).min(n));
    if !run.has_events() {
        return json!({"note": "no spans in this run (Diagnostics build with XPROF_SPANS=1 needed)"});
    }
    let frame_ms = run.col(&run.hello.frame).cloned().unwrap_or_default();
    let mut groups: BTreeMap<(String, String), (u64, u32, std::collections::BTreeSet<usize>)> = BTreeMap::new();
    let mut path: BTreeMap<String, u64> = BTreeMap::new();
    let (mut with, mut without) = ((0usize, 0.0f64), (0usize, 0.0f64));
    let mut total_ms = 0.0;
    for i in lo..hi {
        let Some(f) = detail::frame_against(run, i, 0) else { continue };
        let fm = frame_ms.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
        total_ms += fm;
        if f.stalls.is_empty() {
            without = (without.0 + 1, without.1 + fm);
        } else {
            with = (with.0 + 1, with.1 + fm);
        }
        for s in &f.stalls {
            let g = groups.entry((s.why.clone(), s.detail.clone().unwrap_or_default())).or_default();
            g.0 += s.took_us;
            g.1 += 1;
            g.2.insert(i);
        }
        for (t, w, _, us) in detail::path_sum(run, &f.path) {
            *path.entry(format!("{t}: {w}")).or_default() += us;
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    let mut path: Vec<_> = path.into_iter().collect();
    path.sort_by(|a, b| b.1.cmp(&a.1));
    json!({
        "frames": hi.saturating_sub(lo), "all_frame_time_ms": r2(total_ms),
        "frames_with_a_stall": {"count": with.0, "mean_frame_ms": r2(with.1 / with.0.max(1) as f64)},
        "frames_without": {"count": without.0, "mean_frame_ms": r2(without.1 / without.0.max(1) as f64)},
        "stalls_by_cause": groups.iter().take(20).map(|((why, d), (us, c, frames))| json!({
            "why": why, "what_collided": d, "total_ms": ms(*us), "pct_of_frame_time": r2(*us as f64 / 1000.0 / total_ms.max(1e-9) * 100.0),
            "stalls": c, "frames": frames.len()})).collect::<Vec<_>>(),
        "critical_path_most_common": path.iter().take(15).map(|(w, us)| json!({"step": w, "total_ms": ms(*us), "pct_of_frame_time": r2(*us as f64 / 1000.0 / total_ms.max(1e-9) * 100.0)})).collect::<Vec<_>>(),
    })
}

/// An operation of a captured frame that is not a draw, or a draw in short, for matching and listing.
fn op_json(op: &crate::capture::Op) -> Value {
    match &op.draw {
        Some(d) => json!({"kind": d.kind, "pipeline": d.pipeline, "shaders": d.shaders,
            "targets": d.targets.iter().chain(&d.depth).map(|t| format!("{} {}", t.id, t.text())).collect::<Vec<_>>(),
            "stand_ins": d.reads.iter().filter_map(|r| r.stand_in.as_ref()).collect::<Vec<_>>()}),
        None => json!({"list": op.list, "text": op.text}),
    }
}
