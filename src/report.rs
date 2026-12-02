//! `xprof report <run> [frame…] [--slowest N]`: a frame's analysis as text (for reading in a terminal, pasting
//! into a bug report, or a tool such as an assistant reading it).

use crate::detail::{self, Domain};
use crate::live::{Run, med_p95};

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

pub fn print(run: &mut Run, frames: &[usize]) {
    let frame_ms = run.col(&run.hello.frame).cloned().unwrap_or_default();
    println!("run {} · {} frames · {} events · {:?}", run.name, run.t.len(), run.events, run.hello.meta.get("Profile"));
    for &i in frames {
        let usual = med_p95(frame_ms[i.saturating_sub(detail::BEFORE)..i].iter().copied()).map_or(f64::NAN, |m| m.0);
        println!("\n=== frame {i} (game frame {}): {:.1} ms, usually {usual:.1}", run.n[i], frame_ms[i]);
        // The layer's numbers that moved most.
        let mut rows: Vec<(String, f64, f64)> = run
            .hello
            .series
            .iter()
            .enumerate()
            .filter(|(_, s)| s.key != run.hello.frame && !s.key.starts_with("vram."))
            .map(|(c, s)| {
                let col = &run.cols[c];
                let was = med_p95(col[i.saturating_sub(detail::BEFORE)..i].iter().copied()).map_or(0.0, |m| m.0);
                (format!("{} ({})", s.label, s.unit), col[i], was)
            })
            .filter(|r| r.1.is_finite())
            .collect();
        rows.sort_by(|a, b| (b.1 - b.2).total_cmp(&(a.1 - a.2)));
        println!("-- the layer's numbers (this / usually)");
        for (l, v, w) in rows.iter().take(8) {
            println!("  {v:>9.2} {w:>9.2}  {l}");
        }
        let Some(f) = detail::frame(run, i) else {
            println!("  (nothing recorded inside this frame)");
            continue;
        };
        let total = (f.to - f.from).max(1) as f64;
        println!("-- critical path (added up)");
        for (t, w, d, us) in detail::path_sum(run, &f.path).iter().take(12) {
            println!("  {:>8.2} ms {:>5.1}%  {:<20} {:<7} {w}", ms(*us), *us as f64 / total * 100.0, t, d.label());
        }
        println!("-- critical path (in order)");
        for s in f.path.iter().rev().filter(|s| s.t1 - s.t0 >= 500) {
            let by = s.woken_by.map_or(String::new(), |b| format!("  → released by {}", run.thread(b)));
            println!("  at {:>7.2} took {:>7.2}  {:<20} {}{by}", ms(s.t0 - f.from), ms(s.t1 - s.t0), run.thread(s.thread), s.what);
        }
        println!("-- what grew (leaving out helper pools waiting for work)");
        for g in f.grew.iter().filter(|g| !(g.domain == Domain::Wait && helper_pool(&g.path))).take(15) {
            println!("  +{:>8.2} ({:>8.2} vs {:>8.2})  {}", ms(g.now_us - g.was_us), ms(g.now_us), ms(g.was_us), g.path);
        }
        println!("-- stalls: the game read memory GPU work may write ({})", f.stalls.len());
        for s in f.stalls.iter().take(10) {
            let by: Vec<String> = s.by.iter().take(3).map(|(n, c)| format!("{n} x{c}")).collect();
            let place = if s.read_at == 0 { "not a read".to_string() } else { format!("read 0x{:x}, write from 0x{:x}", s.read_at, s.waits_for) };
            println!("  {:>8.2} ms on {:<16} {place}: {} · by {}", ms(s.took_us), s.thread, s.why, by.join(", "));
            if let Some(d) = &s.detail {
                println!("             what collided: {d}");
            }
        }
        let mb = |b: u64| b as f64 / 1048576.0;
        println!("-- copy-back: {:.2} MB in {} buffers", mb(f.copy_back.iter().map(|t| t.bytes).sum()), f.copy_back.len());
        for t in f.copy_back.iter().take(8) {
            let by: Vec<String> = t.by.iter().take(3).map(|(n, c)| format!("{n} x{c}")).collect();
            println!("  {:>7.3} MB x{} {:>6.2} ms at 0x{:x} · by {}", mb(t.bytes), t.times, ms(t.took_us), t.address, by.join(", "));
        }
        println!("-- sent to the GPU: {:.2} MB in {} buffers", mb(f.uploads.iter().map(|t| t.bytes).sum()), f.uploads.len());
        // The sender's two busiest threads, two levels deep.
        let mut busiest: Vec<&crate::detail::ThreadTree> = f.threads.iter().filter(|t| !t.game).collect();
        busiest.sort_by(|a, b| b.work_us.cmp(&a.work_us));
        for t in busiest.into_iter().take(2) {
            println!("-- {}: work {:.1} ms, waits {:.1} ms", t.name, ms(t.work_us), ms(t.wait_us));
            for n in t.roots.iter().take(6) {
                println!("  {:>8.2} (self {:>7.2}) x{:<4} {}", ms(n.total_us), ms(n.self_us), n.calls, n.name);
                for c in n.children.iter().take(6) {
                    println!("      {:>8.2} (self {:>7.2}) x{:<4} {}", ms(c.total_us), ms(c.self_us), c.calls, c.name);
                }
            }
        }
    }
}

/// A pool of helper threads (named `name-<number>`, as `worker-3`): their waits are waiting for work, not a cause.
fn helper_pool(path: &str) -> bool {
    let thread = path.split(" / ").next().unwrap_or(path);
    thread.rsplit_once('-').is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The `n` slowest frames (by frame time), slowest first.
pub fn slowest(run: &Run, n: usize) -> Vec<usize> {
    let Some(c) = run.col(&run.hello.frame) else { return Vec::new() };
    let mut idx: Vec<usize> = (detail::BEFORE..c.len()).filter(|&i| c[i].is_finite()).collect();
    idx.sort_by(|&a, &b| c[b].total_cmp(&c[a]));
    idx.truncate(n);
    idx
}

/// `xprof export <run> [out.csv]`: one row per frame (a table any tool can graph or sort): the layer's numbers,
/// and from the recorded events the stalls, copy-back, uploads and the critical path's three largest steps.
pub fn export(run: &mut Run, out: &mut dyn std::io::Write) -> std::io::Result<()> {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let series: Vec<(usize, String)> = run
        .hello
        .series
        .iter()
        .enumerate()
        .map(|(i, s)| (i, if s.unit.is_empty() { s.key.clone() } else { format!("{} ({})", s.key, s.unit) }))
        .collect();
    let mut head: Vec<String> = vec!["frame".into(), "game_frame".into(), "seconds".into()];
    head.extend(series.iter().map(|s| quote(&s.1)));
    head.extend(
        [
            "private_mb",
            "commit_left_mb",
            "stall_ms",
            "stalls",
            "top_stall_why",
            "top_stall_shaders",
            "top_stall_detail",
            "copy_back_mb",
            "copy_back_buffers",
            "top_copy_back_shaders",
            "uploaded_mb",
            "path_1",
            "path_1_ms",
            "path_2",
            "path_2_ms",
            "path_3",
            "path_3_ms",
        ]
        .map(String::from),
    );
    writeln!(out, "{}", head.join(","))?;
    let mb = |b: u64| b as f64 / 1048576.0;
    let mut m = 0;
    for i in 1..run.t.len() {
        let mut row: Vec<String> = vec![i.to_string(), run.n[i].to_string(), format!("{:.3}", run.t[i])];
        row.extend(series.iter().map(|&(c, _)| {
            let v = run.cols[c][i];
            if v.is_finite() { format!("{v:.3}") } else { String::new() }
        }));
        // The memory sample nearest before this frame.
        while m + 1 < run.mem.len() && run.mem[m + 1][0] <= run.t[i] {
            m += 1;
        }
        match run.mem.get(m) {
            Some(s) => row.extend([format!("{:.0}", s[1]), format!("{:.0}", s[3])]),
            None => row.extend([String::new(), String::new()]),
        }
        let f = run.has_events().then(|| detail::frame_against(run, i, 0)).flatten();
        match f {
            Some(f) => {
                let stall: u64 = f.stalls.iter().map(|s| s.took_us).sum();
                let top = f.stalls.first();
                let shaders = |by: &[(String, u32)]| by.iter().take(2).map(|b| b.0.clone()).collect::<Vec<_>>().join(" ");
                row.push(format!("{:.2}", ms(stall)));
                row.push(f.stalls.len().to_string());
                row.push(quote(top.map_or("", |s| s.why.as_str())));
                row.push(quote(&top.map_or(String::new(), |s| shaders(&s.by))));
                row.push(quote(top.and_then(|s| s.detail.as_deref()).unwrap_or("")));
                row.push(format!("{:.3}", mb(f.copy_back.iter().map(|t| t.bytes).sum())));
                row.push(f.copy_back.len().to_string());
                row.push(quote(&f.copy_back.first().map_or(String::new(), |t| shaders(&t.by))));
                row.push(format!("{:.3}", mb(f.uploads.iter().map(|t| t.bytes).sum())));
                let path = detail::path_sum(run, &f.path);
                for k in 0..3 {
                    match path.get(k) {
                        Some((t, w, _, us)) => row.extend([quote(&format!("{t}: {w}")), format!("{:.2}", ms(*us))]),
                        None => row.extend([String::new(), String::new()]),
                    }
                }
            }
            None => row.extend(std::iter::repeat_n(String::new(), 15)),
        }
        writeln!(out, "{}", row.join(","))?;
    }
    Ok(())
}
