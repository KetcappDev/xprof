//! xprof: a live profiler for D3D12 renderers and translation layers written in Rust. The game sends its numbers (see the layer's
//! `xprof` module); xprof shows every frame, takes a clicked one apart, and keeps every run to look at later.
//!
//!   xprof                  listen for the game, show it live, and list saved runs
//!   xprof <run folder>     open a saved run (they are kept in %LOCALAPPDATA%\xprof\runs)
//!   xprof report <run folder> [frame…] [--slowest N]    a frame's analysis as text (default: the 3 slowest)
//!   xprof export <run folder> [out.csv]   one row per frame: numbers, stalls, copy-back, critical path (CSV)
//!   xprof mcp              an MCP server on stdin/stdout for agents (tools over the saved and live runs)

mod app;
mod capture;
mod detail;
mod launch;
mod live;
mod mcp;
mod opportunities;
mod procmem;
mod report;
mod shots;
mod sys;

use std::sync::{Arc, Mutex};

fn main() {
    if let Err(e) = run() {
        eprintln!("xprof: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("mcp") {
        mcp::serve();
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("export") {
        let dir = args.get(1).ok_or("xprof export <run folder> [out.csv]")?;
        let mut run = live::Run::load(std::path::Path::new(dir)).map_err(|e| format!("{dir}: {e}"))?;
        let path = args.get(2).cloned().unwrap_or_else(|| std::path::Path::new(dir).join("frames.csv").display().to_string());
        let mut out = std::io::BufWriter::new(std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?);
        report::export(&mut run, &mut out).map_err(|e| e.to_string())?;
        println!("{path}");
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("report") {
        let dir = args.get(1).ok_or("xprof report <run folder> [frame…] [--slowest N]")?;
        let mut run = live::Run::load(std::path::Path::new(dir)).map_err(|e| format!("{dir}: {e}"))?;
        let slowest = args.iter().position(|a| a == "--slowest").and_then(|i| args.get(i + 1)).and_then(|n| n.parse().ok());
        let mut frames: Vec<usize> = args[2..].iter().filter_map(|a| a.parse().ok()).filter(|&f| Some(f) != slowest).collect();
        if frames.is_empty() || slowest.is_some() {
            frames.extend(report::slowest(&run, slowest.unwrap_or(3)));
        }
        frames.retain(|&f| f > 0 && f < run.t.len());
        report::print(&mut run, &frames);
        return Ok(());
    }
    let current: live::Shared = Arc::new(Mutex::new(None));
    let capture = args.iter().any(|a| a == "--capture");
    let saved = match args.iter().find(|a| !a.starts_with("--")) {
        Some(f) => Some(live::Run::load(std::path::Path::new(&f)).map_err(|e| format!("{f}: {e}"))?),
        None => None,
    };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1500.0, 1000.0]).with_title("xprof"),
        ..Default::default()
    };
    eframe::run_native(
        "xprof",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            // Another xprof may be listening already: this one then shows saved runs only.
            let listening = live::listen(current.clone(), move || ctx.request_repaint());
            if let Err(e) = &listening {
                eprintln!("xprof: not listening on {}: {e}", live::ADDR);
            }
            let mut app = app::App::new(current, saved);
            app.capture_open = capture;
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}
