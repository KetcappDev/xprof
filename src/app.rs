//! The window: frames as stacked bars (click one), memory under them on the same frames, and the clicked frame
//! taken apart below. Live runs and saved ones look the same.

use crate::detail::{self, Domain, Frame, Node};
use crate::live::{Kind, Run, Shared, med_p95};
use eframe::egui::{self, Color32, RichText};
use egui_plot::{Bar, BarChart, HLine, Line, MarkerShape, Plot, PlotPoints, Points, VLine};
use std::collections::HashSet;

const COLORS: [Color32; 6] = [
    Color32::from_rgb(86, 156, 214),
    Color32::from_rgb(230, 145, 56),
    Color32::from_rgb(106, 176, 76),
    Color32::from_rgb(200, 90, 150),
    Color32::from_rgb(220, 200, 80),
    Color32::from_rgb(140, 120, 200),
];
const REST: Color32 = Color32::from_gray(110);
const HOT: Color32 = Color32::from_rgb(235, 110, 90);
const AXIS: &str = "frame axis";

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Overview,
    Path,
    Grew,
    Hierarchy,
    BySelf,
    Transfers,
    Threads,
}

/// What the detail panel shows the occurrences of: a name id, on one thread or all.
#[derive(Clone, Copy, PartialEq)]
struct Pick {
    id: u32,
    thread: Option<u32>,
}

pub struct App {
    live: Shared,
    saved: Option<Run>,
    runs: Vec<(std::path::PathBuf, f64)>,
    selected: Option<usize>,
    follow: bool,
    shown: usize,
    /// The frames the chart showed last (when not following).
    view: (f64, f64),
    /// Frames to bring into view once (a frame chosen elsewhere, as a spike).
    jump: Option<(f64, f64)>,
    tab: Tab,
    open: HashSet<String>,
    pick: Option<Pick>,
    frame: Option<Frame>,
    error: String,
    /// The Shaders window: open, the shader whose code is shown, its filter, and what was asked of the game.
    shaders_open: bool,
    runtime_open: bool,
    opps_open: bool,
    opps_kind: &'static str,
    /// The last analysis (run name, report), or what is being done.
    opps: std::sync::Arc<std::sync::Mutex<Option<Result<(String, crate::opportunities::Report), String>>>>,
    opps_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    shader: Option<String>,
    shader_filter: String,
    asked: HashSet<String>,
    compare_open: bool,
    /// The Frame capture window: open, the capture shown (its file and contents), the operation picked, the
    /// list's filter and the finding it is narrowed to.
    pub capture_open: bool,
    capture: Option<(std::path::PathBuf, crate::capture::Capture)>,
    capture_op: Option<usize>,
    capture_filter: String,
    capture_finding: Option<usize>,
    /// The capture lists copies and waits too; a draw's every view, not only its stand-ins.
    capture_all_ops: bool,
    capture_all_reads: bool,
    /// The pixel picked on the capture's picture (0..1 across and down); the pixel history loaded (its
    /// frame, if it came); the middle lists that history (every step, or only changes); the number of
    /// captures when one was asked for (the next to come is shown).
    pixel_pick: Option<(f64, f64)>,
    pixels: Option<(u64, Option<crate::capture::Pixels>)>,
    capture_pixels_view: bool,
    capture_all_steps: bool,
    capture_wait: Option<usize>,
    /// The capture's picture shown big for picking a pixel, and its zoom.
    pick_big: bool,
    pick_scale: f32,
    /// The Shaders window lists only wave64 compute programs.
    waves_only: bool,
    /// Run B of the Compare window (A is the run shown).
    compare_b: Option<Run>,
    compare_shot: Option<String>,
    /// Pictures shown, by path (a difference picture: both paths): its texture and a line about it.
    pictures: std::collections::HashMap<String, Result<(egui::TextureHandle, String), String>>,
    /// What the last screenshot did.
    shot_note: String,
}

impl App {
    pub fn new(live: Shared, saved: Option<Run>) -> Self {
        Self {
            live,
            saved,
            runs: crate::live::saved(),
            selected: None,
            follow: true,
            shown: 300,
            view: (0.0, 300.0),
            jump: None,
            tab: Tab::Overview,
            open: HashSet::new(),
            pick: None,
            frame: None,
            error: String::new(),
            shaders_open: false,
            runtime_open: false,
            opps_open: false,
            opps_kind: "all",
            opps: Default::default(),
            opps_running: Default::default(),
            shader: None,
            shader_filter: String::new(),
            asked: HashSet::new(),
            compare_open: false,
            capture_open: false,
            capture: None,
            capture_op: None,
            capture_filter: String::new(),
            capture_finding: None,
            capture_all_ops: false,
            capture_all_reads: false,
            pixel_pick: None,
            pixels: None,
            capture_pixels_view: false,
            capture_all_steps: false,
            capture_wait: None,
            pick_big: false,
            pick_scale: 1.0,
            waves_only: false,
            compare_b: None,
            compare_shot: None,
            pictures: Default::default(),
            shot_note: String::new(),
        }
    }
}

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

fn swatch(ui: &mut egui::Ui, color: Color32, text: &str) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 2.0, color);
    ui.label(text);
    ui.add_space(8.0);
}

fn domain_color(d: Domain) -> Color32 {
    match d {
        Domain::Layer => Color32::from_rgb(86, 156, 214),
        Domain::Game => Color32::from_rgb(106, 176, 76),
        Domain::Wait => Color32::from_rgb(230, 145, 56),
        Domain::Kernel => Color32::from_rgb(200, 90, 150),
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        // The run shown: a saved one, else the live one.
        let mut saved = self.saved.take();
        let live = self.live.clone();
        let mut guard = live.lock().unwrap();
        match saved.as_mut().or(guard.as_mut()) {
            Some(run) => self.show(ui, run),
            None => {
                self.top_bar(ui, None);
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.heading("Waiting for the game");
                    ui.label(format!("xprof listens on {}. Start the game (with a sender built in) with this environment variable:", crate::live::ADDR));
                    ui.code("XPROF=1");
                    ui.label("To see inside each frame (what ran, on which thread, what waited), add:");
                    ui.code("XPROF_SPANS=1");
                    ui.label("Or open a saved run from the list at the top.");
                    ui.add_space(24.0);
                    // (required to stay in copies and modified versions: NOTICE)
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("xprof by KetcappDev").weak());
                        ui.hyperlink_to("github.com/KetcappDev/xprof", "https://github.com/KetcappDev/xprof");
                        ui.label(RichText::new("· GPL-3.0").weak());
                    });
                });
            }
        }
        drop(guard);
        // A run picked in the top bar this frame replaces the one shown.
        if self.saved.is_none() {
            self.saved = saved;
        }
    }
}

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui, run: Option<&Run>) {
        egui::Panel::top("status").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let label = match run {
                    Some(r) if r.live => format!("● live: {}", r.name),
                    Some(r) => r.name.clone(),
                    None => "waiting for the game".into(),
                };
                egui::ComboBox::from_id_salt("runs").selected_text(label).width(260.0).show_ui(ui, |ui| {
                    if ui.selectable_label(false, "● the live game").clicked() {
                        self.saved = None;
                        self.reset();
                    }
                    for (path, mb) in self.runs.clone() {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                        if ui.selectable_label(false, format!("{name}   ({mb:.0} MB)")).clicked() {
                            match Run::load(&path) {
                                Ok(r) => {
                                    self.saved = Some(r);
                                    self.reset();
                                }
                                Err(e) => self.error = format!("{name}: {e}"),
                            }
                        }
                    }
                });
                if ui.small_button("⟳").on_hover_text("Look for new saved runs").clicked() {
                    self.runs = crate::live::saved();
                }
                if let Some(run) = run {
                    let failed = run.shaders.values().filter(|s| s.state == "failed").count();
                    let label = if failed > 0 { format!("Shaders ({}, {failed} failed)", run.shaders.len()) } else { format!("Shaders ({})", run.shaders.len()) };
                    if ui.selectable_label(self.shaders_open, label).clicked() {
                        self.shaders_open = !self.shaders_open;
                    }
                    if ui.selectable_label(self.opps_open, "Opportunities").on_hover_text("What to fix first, over the run").clicked() {
                        self.opps_open = !self.opps_open;
                    }
                    let calls: u64 = run.stubs.values().sum();
                    let label = if calls > 0 { format!("Runtime (⚠ {calls} calls not implemented)") } else { "Runtime".to_string() };
                    if ui.selectable_label(self.runtime_open, label).clicked() {
                        self.runtime_open = !self.runtime_open;
                    }
                    if ui
                        .selectable_label(self.capture_open, "Frame capture")
                        .on_hover_text("One frame's draws and dispatches with what each reads: find the draw behind a black texture, a grey material or a blocky area")
                        .clicked()
                    {
                        self.capture_open = !self.capture_open;
                    }
                    if ui.selectable_label(self.compare_open, "Compare").on_hover_text("This run against another: numbers, switches and screenshots").clicked() {
                        self.compare_open = !self.compare_open;
                    }
                    if run.live
                        && ui.button("📷 Screenshot").on_hover_text("A picture of the game now, kept with the run (it can be behind other windows, not minimized)").clicked()
                    {
                        let label = format!("frame-{}", run.t.len());
                        self.shot_note = match crate::shots::take(&run.dir, run.hello.pid, &label) {
                            Ok(_) => format!("saved {label}"),
                            Err(e) => format!("no screenshot: {e}"),
                        };
                    }
                    if !self.shot_note.is_empty() {
                        ui.label(RichText::new(&self.shot_note).weak());
                    }
                }
                if let Some(run) = run {
                    if !run.live && self.saved.is_none() {
                        ui.label("■ the game closed: everything stays here to look at");
                    }
                    ui.label(format!("{} · {} frames · {} events", run.hello.app, run.t.len(), run.events));
                    for (k, v) in run.hello.meta.iter().filter(|(k, _)| k.as_str() != "Switches") {
                        ui.label(format!("· {k}: {v}"));
                    }
                    if run.lost > 0 {
                        ui.colored_label(Color32::YELLOW, format!("· {} events dropped by the game (viewer too slow)", run.lost));
                    }
                }
                if !self.error.is_empty() {
                    ui.colored_label(HOT, &self.error);
                }
            });
            if let Some(sw) = run.and_then(|r| r.hello.meta.get("Switches")) {
                ui.collapsing("Switches of this run", |ui| {
                    ui.label(sw);
                });
            }
        });
    }

    fn reset(&mut self) {
        self.selected = None;
        self.frame = None;
        self.pick = None;
        self.follow = true;
    }

    fn show(&mut self, ui: &mut egui::Ui, run: &mut Run) {
        self.top_bar(ui, Some(run));
        if self.shaders_open {
            self.shaders_window(ui.ctx(), run);
        }
        if self.runtime_open {
            self.runtime_window(ui.ctx(), run);
        }
        if self.opps_open {
            self.opportunities_window(ui.ctx(), run);
        }
        if self.capture_open {
            self.capture_window(ui.ctx(), run);
        }
        if self.compare_open {
            self.compare_window(ui.ctx(), run);
        }
        if let Some(sel) = self.selected
            && self.frame.as_ref().is_none_or(|f| f.index != sel)
            && run.has_events()
        {
            self.frame = detail::frame(run, sel);
            self.pick = None;
        }
        egui::Panel::bottom("detail").resizable(true).default_size(460.0).min_size(260.0).show(ui, |ui| {
            self.detail_panel(ui, run);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            summary(ui, run);
            ui.horizontal(|ui| {
                ui.add(egui::Slider::new(&mut self.shown, 50..=3000).logarithmic(true).text("frames shown"));
                if ui.selectable_label(self.follow, "Follow the newest").clicked() {
                    self.follow = !self.follow;
                }
                ui.label(RichText::new("Click a bar to look inside that frame · drag sideways to go back · ◀ ▶ below step frames").weak());
            });
            self.frame_chart(ui, run);
            memory_chart(ui, run, self.selected);
            load_chart(ui, run, self.selected);
        });
    }

    fn frame_chart(&mut self, ui: &mut egui::Ui, run: &Run) {
        let n = run.t.len();
        let Some(frame_ms) = run.col(&run.hello.frame) else { return };
        let stacked: Vec<(usize, &str)> = run
            .hello
            .stack
            .iter()
            .filter_map(|k| run.hello.series.iter().position(|s| &s.key == k).map(|i| (i, run.hello.series[i].label.as_str())))
            .collect();
        if let Some(v) = self.jump {
            self.view = v;
        }
        // The bars of the frames in view (and a few beyond, for dragging).
        let (lo, hi) = if self.follow {
            (n.saturating_sub(self.shown), n)
        } else {
            let width = (self.view.1 - self.view.0).max(10.0);
            ((self.view.0 - width).max(0.0) as usize, ((self.view.1 + width) as usize).min(n))
        };
        let lo = lo.min(hi);
        ui.horizontal_wrapped(|ui| {
            for (c, &(_, label)) in stacked.iter().enumerate() {
                swatch(ui, COLORS[c % COLORS.len()], label);
            }
            swatch(ui, REST, "Rest of the frame (game threads, other work)");
            swatch(ui, Color32::from_rgb(200, 60, 60), &format!("{:.0} fps line", run.hello.target_fps));
        });
        let mut charts: Vec<BarChart> = Vec::new();
        let mut below = vec![0.0f64; hi - lo];
        for (c, &(si, label)) in stacked.iter().enumerate() {
            let color = COLORS[c % COLORS.len()];
            let bars: Vec<Bar> = (lo..hi)
                .map(|i| {
                    let v = run.cols[si][i];
                    let v = if v.is_finite() { v } else { 0.0 };
                    let bar = Bar::new(i as f64, v).base_offset(below[i - lo]).width(0.85).fill(color);
                    below[i - lo] += v;
                    bar
                })
                .collect();
            charts.push(BarChart::new(label, bars).color(color));
        }
        let rest: Vec<Bar> = (lo..hi)
            .map(|i| {
                let total = if frame_ms[i].is_finite() { frame_ms[i] } else { 0.0 };
                Bar::new(i as f64, (total - below[i - lo]).max(0.0)).base_offset(below[i - lo]).width(0.85).fill(REST)
            })
            .collect();
        charts.push(BarChart::new("Rest of the frame", rest).color(REST));
        let target = 1000.0 / run.hello.target_fps.max(1.0);
        let (selected, follow, shown) = (self.selected, self.follow, self.shown);
        let jump = self.jump.take();
        let response = Plot::new("frames")
            .height(230.0)
            .link_axis(egui::Id::NULL.with(AXIS), [true, false])
            .link_cursor(egui::Id::NULL.with(AXIS), [true, false])
            .allow_scroll(false)
            .allow_zoom(false)
            .allow_boxed_zoom(false)
            .allow_drag([true, false])
            .allow_double_click_reset(false)
            .y_axis_label("ms")
            .x_axis_label("frame (since xprof connected)")
            .show(ui, |p| {
                let (x0, x1) = if follow {
                    let first = n.saturating_sub(shown);
                    p.set_plot_bounds_x(first as f64 - 1.0..=n as f64);
                    (first, n)
                } else {
                    if let Some((a, b)) = jump {
                        p.set_plot_bounds_x(a..=b);
                    }
                    let b = p.plot_bounds();
                    (b.min()[0].max(0.0) as usize, (b.max()[0].max(0.0) as usize + 1).min(n))
                };
                // The height of the frames in view, from their 95th percentile: one hitch of seconds (a load) would
                // flatten every other bar. Taller bars are cut at the top and marked.
                let mut seen: Vec<f64> = (x0.min(x1)..x1).map(|i| frame_ms[i]).filter(|v| v.is_finite()).collect();
                seen.sort_by(f64::total_cmp);
                let p95 = seen.get(seen.len().saturating_sub(1) * 95 / 100).copied().unwrap_or(target);
                let top = (p95 * 1.4).max(target * 1.5);
                p.set_plot_bounds_y(0.0..=top);
                for c in charts {
                    p.bar_chart(c);
                }
                let over: Vec<[f64; 2]> = (x0.min(x1)..x1).filter(|&i| frame_ms[i] > top).map(|i| [i as f64, top * 0.97]).collect();
                if !over.is_empty() {
                    p.points(Points::new("taller than shown (cut)", PlotPoints::from(over)).shape(MarkerShape::Up).radius(5.0).color(HOT));
                }
                p.hline(HLine::new("fps line", target).color(Color32::from_rgb(200, 60, 60)));
                if let Some(s) = selected {
                    p.vline(VLine::new("selected", s as f64).color(Color32::WHITE).width(2.0));
                }
                let b = p.plot_bounds();
                (p.pointer_coordinate(), (b.min()[0], b.max()[0]))
            });
        self.view = response.inner.1;
        if response.response.dragged() {
            self.follow = false;
        }
        if response.response.clicked()
            && let Some(at) = response.inner.0
            && n > 1
        {
            self.selected = Some(at.x.round().clamp(1.0, (n - 1) as f64) as usize);
            self.follow = false;
        }
    }

    fn detail_panel(&mut self, ui: &mut egui::Ui, run: &Run) {
        let n = run.t.len();
        let Some(sel) = self.selected.filter(|&s| s < n) else {
            ui.heading("Click a frame in the chart above");
            ui.label("Tall bars are slow frames. Click one to see what that frame spent its time on, what took longer than in the frames before it, and on which thread.");
            return;
        };
        let frame_ms = run.col(&run.hello.frame).map_or(f64::NAN, |c| c[sel]);
        let before = sel.saturating_sub(detail::BEFORE)..sel;
        let usual = |c: &Vec<f64>| med_p95(c[before.clone()].iter().copied()).map(|m| m.0);
        ui.horizontal(|ui| {
            if ui.button("◀").on_hover_text("Previous frame").clicked() {
                self.selected = Some(sel.saturating_sub(1).max(1));
            }
            if ui.button("▶").on_hover_text("Next frame").clicked() {
                self.selected = Some((sel + 1).min(n - 1));
            }
            if ui.button("⏭ slowest near").on_hover_text("The slowest of the 100 frames around this one").clicked()
                && let Some(c) = run.col(&run.hello.frame)
            {
                let r = sel.saturating_sub(50).max(1)..(sel + 50).min(n);
                self.selected = r.max_by(|&a, &b| c[a].total_cmp(&c[b]));
            }
            ui.heading(format!("Frame {sel} · {frame_ms:.1} ms"));
            if let Some(t) = run.col(&run.hello.frame).and_then(usual) {
                let more = frame_ms - t;
                ui.label(RichText::new(format!("usually {t:.1} ms ({more:+.1})")).color(if more > t * 0.25 { HOT } else { Color32::GRAY }));
            }
            ui.label(RichText::new(format!("game frame {}", run.n[sel])).weak());
        });
        ui.horizontal(|ui| {
            for (t, label) in [
                (Tab::Overview, "Overview"),
                (Tab::Path, "Critical path"),
                (Tab::Grew, "What grew"),
                (Tab::Hierarchy, "Hierarchy"),
                (Tab::BySelf, "By self time"),
                (Tab::Transfers, "Copy-back & transfers"),
                (Tab::Threads, "Threads"),
            ] {
                ui.selectable_value(&mut self.tab, t, label);
            }
        });
        ui.separator();
        let frame = self.frame.as_ref().filter(|f| f.index == sel);
        let pick = self.pick;
        let mut picked = None;
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            let main_width = if pick.is_some() { ui.available_width() * 0.62 } else { ui.available_width() };
            // Top to bottom inside (the row around it lays things side by side).
            let down = egui::Layout::top_down(egui::Align::Min);
            ui.allocate_ui_with_layout(egui::vec2(main_width, height), down, |ui| {
                egui::ScrollArea::both().id_salt("main").auto_shrink([false, false]).show(ui, |ui| {
                    if self.tab != Tab::Overview && frame.is_none() {
                        ui.label("Nothing recorded inside this frame. The game sends it with the Diagnostics build and XPROF_SPANS=1.");
                        return;
                    }
                    match self.tab {
                        Tab::Overview => overview(ui, run, sel, frame, &usual),
                        Tab::Path => path(ui, run, frame.unwrap()),
                        Tab::Grew => grew(ui, frame.unwrap()),
                        Tab::Hierarchy => picked = hierarchy(ui, frame.unwrap(), frame_ms, &mut self.open),
                        Tab::BySelf => picked = by_self(ui, frame.unwrap(), frame_ms),
                        Tab::Transfers => transfers(ui, frame.unwrap()),
                        Tab::Threads => picked = threads(ui, run, frame.unwrap()),
                    }
                });
            });
            if let (Some(p), Some(f)) = (pick, frame) {
                ui.separator();
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), height), down, |ui| {
                    egui::ScrollArea::both().id_salt("pick").auto_shrink([false, false]).show(ui, |ui| {
                        if occurrences(ui, run, f, p) {
                            self.pick = None;
                        }
                    });
                });
            }
        });
        if picked.is_some() {
            self.pick = picked;
        }
    }
}

/// The run in words: speed, smoothness, the largest part and what helps, memory.
fn summary(ui: &mut egui::Ui, run: &Run) {
    let n = run.t.len();
    let last = n.saturating_sub(150);
    let Some(frame) = run.col(&run.hello.frame) else { return };
    let Some((med, p95)) = med_p95(frame[last..].iter().copied()) else {
        ui.label("No frames yet.");
        return;
    };
    let mut lines = vec![format!(
        "Running at {:.1} fps (a frame takes {med:.0} ms; the goal is {:.0} fps).{}",
        1000.0 / med,
        run.hello.target_fps,
        if p95 > med * 1.6 { format!(" Uneven: the slowest frames take {p95:.0} ms, felt as stutter.") } else { String::new() }
    )];
    let prefix = format!("{}.", run.hello.parts);
    if let Some((s, v)) = run
        .hello
        .series
        .iter()
        .enumerate()
        .filter(|(_, s)| s.key.starts_with(&prefix))
        .filter_map(|(i, s)| med_p95(run.cols[i][last..].iter().copied()).map(|m| (s, m.0)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        lines.push(format!("Largest part: {} ({v:.0} ms of {med:.0}). {}", s.label, s.hint));
    }
    if let Some(m) = run.mem.last()
        && m[3].is_finite()
        && m[3] < 4096.0
    {
        lines.push(format!("Windows can hand out only {:.1} GB more memory: close other programs, or let Windows manage the page file.", m[3] / 1024.0));
    }
    if let Some(s) = run.sys.last()
        && s[4] > 1024.0
    {
        lines.push(format!(
            "{:.1} GB of the game's GPU memory is in system RAM (VRAM full): the GPU reads it over PCIe, slower.",
            s[4] / 1024.0
        ));
    }
    for l in lines {
        ui.label(l);
    }
}

fn memory_chart(ui: &mut egui::Ui, run: &Run, selected: Option<usize>) {
    let n = run.t.len();
    if n == 0 {
        return;
    }
    let at_frame = |t: f64| run.t.partition_point(|&x| x < t).min(n - 1) as f64;
    let mut lines: Vec<(String, Color32, Vec<[f64; 2]>)> = Vec::new();
    for (i, label, c) in [(1, "Game's memory (private)", 0), (2, "Game's memory in RAM now", 4), (3, "Memory Windows can still give", 2)] {
        lines.push((label.into(), COLORS[c], run.mem.iter().map(|m| [at_frame(m[0]), m[i] / 1024.0]).collect()));
    }
    // Windows' own counts of the game's GPU memory (sys: 3 VRAM, 4 spilled into RAM).
    for (i, c) in [(3, Color32::from_rgb(90, 200, 200)), (4, HOT)] {
        let points: Vec<[f64; 2]> = run.sys.iter().filter(|s| s[i].is_finite()).map(|s| [at_frame(s[0]), s[i] / 1024.0]).collect();
        if !points.is_empty() {
            lines.push((crate::sys::KEYS[i - 1].1.into(), c, points));
        }
    }
    for (key, c) in [("vram.used", 3), ("vram.budget", 5)] {
        if let (Some(col), Some(s)) = (run.col(key), run.hello.series.iter().find(|s| s.key == key)) {
            lines.push((s.label.clone(), COLORS[c], (0..n).filter(|&i| col[i].is_finite()).step_by(5).map(|i| [i as f64, col[i] / 1024.0]).collect()));
        }
    }
    // The layer's own pools, whatever it declares under "pools." (MB, as GB here).
    for (k, s) in run.hello.series.iter().enumerate().filter(|(_, s)| s.key.starts_with("pools.")) {
        let col = &run.cols[k];
        let color = Color32::from_rgb(120 + (k * 37 % 120) as u8, 140 + (k * 53 % 100) as u8, 200 - (k * 29 % 120) as u8);
        lines.push((s.label.clone(), color, (0..n).filter(|&i| col[i].is_finite()).step_by(5).map(|i| [i as f64, col[i] / 1024.0]).collect()));
    }
    ui.horizontal_wrapped(|ui| {
        ui.strong("Memory (GB):");
        for (label, color, _) in &lines {
            swatch(ui, *color, label);
        }
    });
    Plot::new("memory")
        .height(120.0)
        .link_axis(egui::Id::NULL.with(AXIS), [true, false])
        .link_cursor(egui::Id::NULL.with(AXIS), [true, false])
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .include_y(0.0)
        .show(ui, |p| {
            for (label, color, points) in lines {
                p.line(Line::new(label, PlotPoints::from(points)).color(color));
            }
            if let Some(s) = selected {
                p.vline(VLine::new("selected", s as f64).color(Color32::WHITE));
            }
        });
}

/// How busy the GPU and CPU were with the game (%), and paging (as text: another scale).
fn load_chart(ui: &mut egui::Ui, run: &Run, selected: Option<usize>) {
    let n = run.t.len();
    if n == 0 || run.sys.is_empty() {
        return;
    }
    let at_frame = |t: f64| run.t.partition_point(|&x| x < t).min(n - 1) as f64;
    // Near the selected frame, else the newest.
    let s = selected
        .and_then(|i| run.sys.iter().min_by(|a, b| (a[0] - run.t[i.min(n - 1)]).abs().total_cmp(&(b[0] - run.t[i.min(n - 1)]).abs())))
        .unwrap_or(run.sys.last().unwrap());
    let lines = [(1, COLORS[1]), (2, COLORS[0])];
    ui.horizontal_wrapped(|ui| {
        ui.strong("Load (%):");
        for (i, c) in lines {
            swatch(ui, c, &format!("{} {:.0}", crate::sys::KEYS[i - 1].1, s[i]));
        }
        ui.label(format!("· paging: {:.0} pages read from disk/s, {:.0} page faults/s · RAM free {:.1} GB", s[7], s[8], s[6] / 1024.0))
            .on_hover_text("Pages read from disk while RAM is short mean stutter; while RAM is free they are usually the game streaming its files.");
    });
    Plot::new("load")
        .height(80.0)
        .link_axis(egui::Id::NULL.with(AXIS), [true, false])
        .link_cursor(egui::Id::NULL.with(AXIS), [true, false])
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .include_y(0.0)
        .include_y(100.0)
        .show(ui, |p| {
            for (i, c) in lines {
                let points: Vec<[f64; 2]> = run.sys.iter().filter(|s| s[i].is_finite()).map(|s| [at_frame(s[0]), s[i]]).collect();
                p.line(Line::new(crate::sys::KEYS[i - 1].1, PlotPoints::from(points)).color(c));
            }
            if let Some(s) = selected {
                p.vline(VLine::new("selected", s as f64).color(Color32::WHITE));
            }
        });
}

/// The layer's numbers for this frame against the frames before it, and the first things that grew.
fn overview(ui: &mut egui::Ui, run: &Run, sel: usize, frame: Option<&Frame>, usual: &dyn Fn(&Vec<f64>) -> Option<f64>) {
    let mut rows: Vec<(&crate::live::SeriesDef, f64, f64)> = run
        .hello
        .series
        .iter()
        .enumerate()
        .filter(|(_, s)| s.key != run.hello.frame && !s.key.starts_with("vram."))
        .filter_map(|(i, s)| {
            let v = run.cols[i][sel];
            v.is_finite().then(|| (s, v, usual(&run.cols[i]).unwrap_or(v)))
        })
        .collect();
    rows.sort_by(|a, b| (b.1 - b.2).total_cmp(&(a.1 - a.2)));
    if let Some((s, v, t)) = rows.first().filter(|r| r.1 - r.2 > 1.0) {
        ui.label(RichText::new(format!("Grew the most: {} — {v:.1} {} here, usually {t:.1}.", s.label, s.unit)).strong().color(HOT));
        if !s.hint.is_empty() {
            ui.label(&s.hint);
        }
        ui.add_space(4.0);
    }
    // The critical path in one line: where this frame's time really went.
    if let Some(f) = frame.filter(|f| !f.path.is_empty()) {
        let total = (f.to - f.from).max(1) as f64;
        let top: Vec<String> = detail::path_sum(run, &f.path)
            .iter()
            .take(3)
            .map(|(t, w, _, us)| format!("{w} on {t} ({:.0}%)", *us as f64 / total * 100.0))
            .collect();
        ui.label(RichText::new(format!("Critical path: {}. Only work on this path can make the frame shorter.", top.join(", "))).strong());
        ui.add_space(4.0);
    }
    // The longest stall on GPU work, in words (details in "Copy-back & transfers").
    if let Some(s) = frame.and_then(|f| f.stalls.first()).filter(|s| s.took_us >= 1000) {
        let by = s.by.first().map_or("unknown shaders".to_string(), |b| format!("shaders {}", b.0));
        // A stall with no address is a wait of another kind (a fence the game waits on, a present…).
        let text = if s.read_at == 0 {
            format!("The longest stall: {:.1} ms on {}: {}.", ms(s.took_us), s.thread, s.why)
        } else {
            format!(
                "The longest stall: {:.1} ms on {}, because the game read 0x{:x}, which {by} may write ({}).",
                ms(s.took_us),
                s.thread,
                s.read_at,
                s.why
            )
        };
        ui.label(RichText::new(text).color(HOT));
        if let Some(d) = &s.detail {
            ui.label(RichText::new(format!("What collided: {d}.")).color(HOT));
        }
        ui.add_space(4.0);
    }
    ui.columns(2, |cols| {
        cols[0].strong("The layer's numbers for this frame");
        egui::Grid::new("counters").striped(true).num_columns(4).show(&mut cols[0], |ui| {
            ui.label("");
            ui.strong("this frame");
            ui.strong("usually");
            ui.strong("change");
            ui.end_row();
            for (s, v, t) in &rows {
                let hot = v - t > 1.0 && *v > t * 1.3;
                let text = |x: String| if hot { RichText::new(x).color(HOT).monospace() } else { RichText::new(x).monospace() };
                ui.label(&s.label);
                ui.label(text(format!("{v:.1} {}", s.unit)));
                ui.label(text(format!("{t:.1}")));
                ui.label(text(format!("{:+.1}", v - t)));
                ui.end_row();
            }
        });
        cols[1].strong("What grew inside the frame (top 15)");
        match frame {
            Some(f) => grew_table(&mut cols[1], f, 15),
            None => {
                cols[1].label("Nothing recorded inside this frame. The game sends it with the Diagnostics build and XPROF_SPANS=1.");
            }
        }
    });
}

fn grew(ui: &mut egui::Ui, f: &Frame) {
    ui.label("Everything that took longer in this frame than usual (median of the frames before it), biggest growth first. A path reads thread / outer / inner; waits of threads that sat idle are left out.");
    grew_table(ui, f, 200);
}

fn grew_table(ui: &mut egui::Ui, f: &Frame, rows: usize) {
    egui::Grid::new(("grew", rows)).striped(true).num_columns(4).show(ui, |ui| {
        ui.strong("+ms");
        ui.strong("here");
        ui.strong("usually");
        ui.strong("thread / what");
        ui.end_row();
        for g in f.grew.iter().take(rows) {
            ui.label(RichText::new(format!("+{:.1}", ms(g.now_us - g.was_us))).color(HOT).monospace());
            ui.label(RichText::new(format!("{:.1}", ms(g.now_us))).monospace());
            ui.label(RichText::new(format!("{:.1}", ms(g.was_us))).monospace());
            ui.label(RichText::new(&g.path).color(domain_color(g.domain)));
            ui.end_row();
        }
    });
}

fn legend(ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        for d in [Domain::Layer, Domain::Game, Domain::Wait, Domain::Kernel] {
            swatch(ui, domain_color(d), d.label());
        }
        ui.label(RichText::new("· click a name to list each time it happened in this frame").weak());
    });
}

/// The tree as a table: name (indented, ▶ to open), total, % of the frame, self, calls, kind.
fn hierarchy(ui: &mut egui::Ui, f: &Frame, frame_ms: f64, open: &mut HashSet<String>) -> Option<Pick> {
    legend(ui);
    let mut picked = None;
    egui::Grid::new("hierarchy").striped(true).num_columns(6).min_col_width(60.0).show(ui, |ui| {
        for h in ["what", "total ms", "% frame", "self ms", "calls", "kind"] {
            ui.strong(h);
        }
        ui.end_row();
        for (t, tree) in f.threads.iter().enumerate() {
            let path = format!("{t}");
            let is_open = open.contains(&path) || (t < 2 && !open.contains(&format!("{path}-closed")));
            let title = format!("{} {}{}", if is_open { "▼" } else { "▶" }, tree.name, if tree.game { "  (game thread)" } else { "" });
            if ui.selectable_label(false, RichText::new(title).strong()).clicked() {
                if is_open {
                    open.remove(&path);
                    open.insert(format!("{path}-closed"));
                } else {
                    open.insert(path.clone());
                    open.remove(&format!("{path}-closed"));
                }
            }
            ui.label(RichText::new(format!("{:.1}", ms(tree.work_us))).monospace());
            ui.label(RichText::new(format!("{:.0}%", ms(tree.work_us) / frame_ms * 100.0)).monospace());
            ui.label(RichText::new(format!("waits {:.1}", ms(tree.wait_us))).monospace().weak());
            ui.label("");
            ui.label("thread");
            ui.end_row();
            if is_open {
                for (i, n) in tree.roots.iter().enumerate() {
                    row(ui, n, 1, &format!("{path}/{i}"), frame_ms, tree.tid, open, &mut picked);
                }
            }
        }
    });
    picked
}

#[allow(clippy::too_many_arguments)]
fn row(ui: &mut egui::Ui, n: &Node, depth: usize, path: &str, frame_ms: f64, tid: u32, open: &mut HashSet<String>, picked: &mut Option<Pick>) {
    let is_open = open.contains(path);
    let arrow = if n.children.is_empty() { "  " } else if is_open { "▼" } else { "▶" };
    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * 16.0);
        if !n.children.is_empty() && ui.small_button(arrow).clicked() {
            if is_open {
                open.remove(path);
            } else {
                open.insert(path.to_string());
            }
        }
        let name = ui.selectable_label(false, RichText::new(&n.name).color(domain_color(n.domain)));
        if name.clicked() && n.id != u32::MAX {
            *picked = Some(Pick { id: n.id, thread: Some(tid) });
        }
    });
    ui.label(RichText::new(format!("{:.2}", ms(n.total_us))).monospace());
    ui.label(RichText::new(format!("{:.1}%", ms(n.total_us) / frame_ms * 100.0)).monospace());
    ui.label(RichText::new(format!("{:.2}", ms(n.self_us))).monospace());
    ui.label(RichText::new(format!("{}", n.calls)).monospace());
    ui.label(n.domain.label());
    ui.end_row();
    if is_open {
        for (i, c) in n.children.iter().enumerate() {
            row(ui, c, depth + 1, &format!("{path}/{i}"), frame_ms, tid, open, picked);
        }
    }
}

/// Every name's own time (not what is inside it), summed over all threads: where loops and slow steps show.
fn by_self(ui: &mut egui::Ui, f: &Frame, frame_ms: f64) -> Option<Pick> {
    ui.label("Each step's own time (without what runs inside it), added up over every thread. The top rows are where the time really goes: the first places to look for work that can be cut or done less often.");
    legend(ui);
    let mut picked = None;
    egui::Grid::new("by self").striped(true).num_columns(6).show(ui, |ui| {
        for h in ["self ms", "% frame", "calls", "threads", "kind", "what"] {
            ui.strong(h);
        }
        ui.end_row();
        for r in f.by_self.iter().take(200) {
            ui.label(RichText::new(format!("{:.2}", ms(r.self_us))).monospace());
            ui.label(RichText::new(format!("{:.1}%", ms(r.self_us) / frame_ms * 100.0)).monospace());
            ui.label(RichText::new(format!("{}", r.calls)).monospace());
            ui.label(RichText::new(format!("{}", r.threads)).monospace());
            ui.label(r.domain.label());
            if ui.selectable_label(false, RichText::new(&r.name).color(domain_color(r.domain))).clicked() {
                picked = Some(Pick { id: r.id, thread: None });
            }
            ui.end_row();
        }
    });
    picked
}

/// Each time the picked name happened in the frame. Returns whether it was closed.
fn occurrences(ui: &mut egui::Ui, run: &Run, f: &Frame, p: Pick) -> bool {
    let all: Vec<&crate::live::Event> =
        f.events.iter().filter(|e| e.name == p.id && p.thread.is_none_or(|t| t == e.thread) && e.kind != Kind::Sample).collect();
    let samples = f.events.iter().filter(|e| e.name == p.id && e.kind == Kind::Sample).count();
    let mut closed = false;
    ui.horizontal(|ui| {
        ui.strong(run.name(p.id));
        if ui.small_button("✕").clicked() {
            closed = true;
        }
    });
    let total: u64 = all.iter().map(|e| e.dur).sum();
    ui.label(format!("{} times in this frame, {:.2} ms in all{}", all.len(), ms(total), match p.thread {
        Some(t) => format!(", on {}", run.thread(t)),
        None => ", on every thread".into(),
    }));
    if samples > 0 {
        ui.label(format!("{samples} samples of a game thread were in this code."));
    }
    // Waits: who let them go, added up (the rows below are each time).
    let mut released: std::collections::BTreeMap<(String, String), (u32, u64)> = Default::default();
    for e in all.iter().filter(|e| e.kind == Kind::Wait && e.b == 0) {
        let key = match detail::waker(&f.events, e) {
            Some((by, tw)) => (run.thread(by), detail::spent(run, &f.events, by, e.t0, tw)),
            None => ("no release recorded".into(), String::new()),
        };
        let r = released.entry(key).or_default();
        r.0 += 1;
        r.1 += e.dur;
    }
    if !released.is_empty() {
        let mut rows: Vec<_> = released.into_iter().collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1.1));
        ui.strong("Who let these waits go");
        egui::Grid::new("released").striped(true).num_columns(4).show(ui, |ui| {
            for h in ["waited ms", "times", "released by", "what it spent the wait on"] {
                ui.strong(h);
            }
            ui.end_row();
            for ((by, doing), (n, us)) in rows.iter().take(30) {
                ui.label(RichText::new(format!("{:.2}", ms(*us))).monospace());
                ui.label(RichText::new(format!("{n}")).monospace());
                ui.label(by);
                ui.label(RichText::new(doing).color(domain_color(Domain::Layer)));
                ui.end_row();
            }
        });
        ui.add_space(8.0);
        ui.strong("Each time");
    }
    egui::Grid::new("occurrences").striped(true).num_columns(6).show(ui, |ui| {
        for h in ["at ms", "took ms", "thread", "on", "released by", "what it spent the wait on"] {
            ui.strong(h);
        }
        ui.end_row();
        let mut sorted = all.clone();
        sorted.sort_by_key(|e| std::cmp::Reverse(e.dur));
        for e in sorted.iter().take(300) {
            ui.label(RichText::new(format!("{:.2}", e.t0.saturating_sub(f.from) as f64 / 1000.0)).monospace());
            ui.label(RichText::new(format!("{:.3}", ms(e.dur))).monospace());
            ui.label(run.thread(e.thread));
            // What it was on, who released it, and what that one was doing then.
            let (on, by, doing) = match e.kind {
                Kind::Wait if e.b != 0 => (format!("{} (GPU fence {})", run.object(e.a), e.b), "the GPU".to_string(), String::new()),
                Kind::Wait => match detail::waker(&f.events, e) {
                    Some((by, tw)) => (
                        run.object(e.a),
                        run.thread(by),
                        detail::spent(run, &f.events, by, e.t0, tw),
                    ),
                    None => (run.object(e.a), "no release recorded".into(), String::new()),
                },
                Kind::Calls => (format!("{} calls", e.a), String::new(), String::new()),
                Kind::Kernel => (format!("{} bytes", e.a), String::new(), String::new()),
                Kind::Poll => (format!("fence 0x{:x}, value {}", e.a, e.b), String::new(), String::new()),
                _ => (String::new(), String::new(), String::new()),
            };
            ui.label(RichText::new(on).monospace());
            ui.label(by);
            ui.label(RichText::new(doing).color(domain_color(Domain::Layer)));
            ui.end_row();
        }
    });
    closed
}

/// Each thread's work and waits across the frame, as boxes on a time line.
fn threads(ui: &mut egui::Ui, run: &Run, f: &Frame) -> Option<Pick> {
    let mut picked = None;
    let (from, to) = (f.from, f.to);
    let mut rows: std::collections::BTreeMap<u32, Vec<&crate::live::Event>> = Default::default();
    for e in f.events.iter().filter(|e| e.dur > 0 && e.kind != Kind::Sample) {
        rows.entry(e.thread).or_default().push(e);
    }
    let mut rows: Vec<(u32, Vec<&crate::live::Event>)> = rows.into_iter().collect();
    // Threads that work first; idle ones (one long wait) last.
    rows.sort_by_key(|(_, es)| std::cmp::Reverse(es.iter().filter(|e| e.kind != Kind::Wait).map(|e| e.dur).sum::<u64>()));
    legend(ui);
    ui.label(RichText::new(format!("0 to {:.1} ms · hover a box for what it is, click it to list each time it happened", ms(to - from))).weak());
    let width = ui.available_width() - 190.0;
    let span = (to - from).max(1) as f32;
    for (tid, es) in rows.iter().take(40) {
        ui.horizontal(|ui| {
            ui.add_sized([180.0, 20.0], egui::Label::new(RichText::new(run.thread(*tid)).monospace().small()).truncate());
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 20.0), egui::Sense::click());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, Color32::from_gray(28));
            let mut hovered = None;
            for e in es {
                let x0 = rect.left() + (e.t0.max(from) - from) as f32 / span * width;
                let x1 = rect.left() + ((e.t0 + e.dur).min(to) - from) as f32 / span * width;
                let d = match e.kind {
                    Kind::Wait | Kind::Poll => Domain::Wait,
                    Kind::Kernel => Domain::Kernel,
                    _ => Domain::Layer,
                };
                let r = egui::Rect::from_x_y_ranges(x0..=x1.max(x0 + 1.0), rect.y_range().shrink(1.0));
                painter.rect_filled(r, 1.0, domain_color(d));
                let name = detail::label(run, e);
                if r.width() > 70.0 {
                    painter.text(r.left_center() + egui::vec2(3.0, 0.0), egui::Align2::LEFT_CENTER, &name, egui::FontId::proportional(11.0), Color32::BLACK);
                }
                // The smallest box under the pointer: the innermost span.
                if response.hover_pos().is_some_and(|p| r.contains(p)) && hovered.as_ref().is_none_or(|h: &(String, u64, u32)| e.dur < h.1) {
                    hovered = Some((name, e.dur, e.name));
                }
            }
            if let Some((name, dur, id)) = hovered {
                if response.clicked() {
                    picked = Some(Pick { id, thread: Some(*tid) });
                }
                response.on_hover_text(format!("{name} · {:.2} ms · click: each time it happened", ms(dur)));
            }
        });
    }
    picked
}

/// Copy-back causality: stalls on GPU work, what was copied back and which shaders made it necessary, what
/// was sent to the GPU.
fn transfers(ui: &mut egui::Ui, f: &Frame) {
    let mb = |b: u64| b as f64 / 1048576.0;
    let shaders = |by: &[(String, u32)]| -> String {
        if by.is_empty() {
            return "—".into();
        }
        // All of them: which one to look at is the reader's call.
        by.iter().map(|(s, n)| format!("{s} ×{n}")).collect::<Vec<_>>().join(", ")
    };
    ui.strong(format!("Stalls: the game read memory the GPU might still be writing ({})", f.stalls.len()));
    ui.label("The layer had to wait for earlier GPU work to finish and be copied back before the game could go on. The shaders are those declared to write that memory.");
    if f.stalls.is_empty() {
        ui.label(RichText::new("None in this frame.").weak());
    } else {
        egui::Grid::new("stalls").striped(true).num_columns(6).show(ui, |ui| {
            for h in ["waited ms", "thread", "game read at", "why", "in detail: what collided", "written by shaders"] {
                ui.strong(h);
            }
            ui.end_row();
            for s in f.stalls.iter().take(100) {
                ui.label(RichText::new(format!("{:.2}", ms(s.took_us))).monospace().color(if s.took_us >= 1000 { HOT } else { Color32::GRAY }));
                ui.label(&s.thread);
                ui.label(RichText::new(if s.read_at == 0 { "— (not a read)".to_string() } else { format!("0x{:x} (writes from 0x{:x})", s.read_at, s.waits_for) }).monospace());
                ui.label(&s.why);
                ui.label(RichText::new(s.detail.as_deref().unwrap_or("—")).color(HOT));
                ui.label(shaders(&s.by));
                ui.end_row();
            }
        });
    }
    ui.add_space(10.0);
    let total: u64 = f.copy_back.iter().map(|t| t.bytes).sum();
    ui.strong(format!("Copied back from the GPU: {:.2} MB in {} buffers", mb(total), f.copy_back.len()));
    ui.label("What shaders wrote, fetched from the graphics card into the game's memory so its CPU code can read it. A buffer here every frame that the game never reads is copy-back that could be left out.");
    egui::Grid::new("copy back").striped(true).num_columns(5).show(ui, |ui| {
        for h in ["MB", "times", "took ms", "buffer (game address)", "written by shaders"] {
            ui.strong(h);
        }
        ui.end_row();
        for t in f.copy_back.iter().take(100) {
            ui.label(RichText::new(format!("{:.3}", mb(t.bytes))).monospace());
            ui.label(RichText::new(format!("{}", t.times)).monospace());
            ui.label(RichText::new(format!("{:.2}", ms(t.took_us))).monospace());
            ui.label(RichText::new(format!("0x{:x}", t.address)).monospace());
            ui.label(shaders(&t.by));
            ui.end_row();
        }
    });
    ui.add_space(10.0);
    let total: u64 = f.uploads.iter().map(|t| t.bytes).sum();
    ui.strong(format!("Sent to the GPU: {:.2} MB in {} buffers", mb(total), f.uploads.len()));
    ui.label("Game memory its CPU changed, sent to the copies on the graphics card.");
    egui::Grid::new("uploads").striped(true).num_columns(3).show(ui, |ui| {
        for h in ["MB", "times", "buffer (game address)"] {
            ui.strong(h);
        }
        ui.end_row();
        for t in f.uploads.iter().take(100) {
            ui.label(RichText::new(format!("{:.3}", mb(t.bytes))).monospace());
            ui.label(RichText::new(format!("{}", t.times)).monospace());
            ui.label(RichText::new(format!("0x{:x}", t.address)).monospace());
            ui.end_row();
        }
    });
}

/// The chain the frame's present came out of, added up and in order.
fn path(ui: &mut egui::Ui, run: &Run, f: &Frame) {
    let total = (f.to - f.from).max(1) as f64;
    ui.label("Starting at the present and walking back in time: what the thread did, and where it waited, which thread let it go and what that thread did before. Every millisecond of the frame is on this path once. Making anything else faster does not make the frame shorter; making something here faster does.");
    if f.path.is_empty() {
        ui.label(RichText::new("No path: nothing was recorded at this frame's present.").weak());
        return;
    }
    legend(ui);
    ui.add_space(4.0);
    ui.strong("Added up");
    egui::Grid::new("path sum").striped(true).num_columns(4).show(ui, |ui| {
        for h in ["ms", "% frame", "thread", "what"] {
            ui.strong(h);
        }
        ui.end_row();
        for (t, w, d, us) in detail::path_sum(run, &f.path).iter().take(40) {
            ui.label(RichText::new(format!("{:.2}", ms(*us))).monospace());
            let pct = *us as f64 / total * 100.0;
            ui.label(RichText::new(format!("{pct:.1}%")).monospace().color(if pct >= 20.0 { HOT } else { Color32::GRAY }));
            ui.label(t);
            ui.label(RichText::new(w).color(domain_color(*d)));
            ui.end_row();
        }
    });
    ui.add_space(10.0);
    ui.strong("In order (from the start of the frame to its present)");
    egui::Grid::new("path steps").striped(true).num_columns(5).show(ui, |ui| {
        for h in ["at ms", "took ms", "thread", "what", ""] {
            ui.strong(h);
        }
        ui.end_row();
        for s in f.path.iter().rev() {
            ui.label(RichText::new(format!("{:.2}", s.t0.saturating_sub(f.from) as f64 / 1000.0)).monospace());
            ui.label(RichText::new(format!("{:.2}", ms(s.t1 - s.t0))).monospace());
            ui.label(run.thread(s.thread));
            ui.label(RichText::new(&s.what).color(domain_color(s.domain)));
            ui.label(s.woken_by.map_or(String::new(), |by| format!("→ released by {}", run.thread(by))));
            ui.end_row();
        }
    });
}

impl App {
    /// Shaders: their translation, the fallback radar (failed ones and dropped draws first), each one's original
    /// code, and turning one's draws off and on while the game runs.
    fn shaders_window(&mut self, ctx: &egui::Context, run: &mut Run) {
        let mut open = self.shaders_open;
        egui::Window::new("Shaders").open(&mut open).default_size([1100.0, 700.0]).show(ctx, |ui| {
            let count = |state: &str| run.shaders.values().filter(|s| s.state == state).count();
            ui.label(format!(
                "{} shaders: {} translated, {} failed (their draws are dropped), {} not used yet.",
                run.shaders.len(),
                count("translated"),
                count("failed"),
                count("not yet")
            ));
            if run.shaders.is_empty() {
                ui.label(RichText::new("The game tells its shaders when xprof connects; a run of an older layer has none.").weak());
            }
            // The fallback radar: what was dropped over the run, by reason.
            let dropped_total: u64 = run.dropped.values().sum();
            if dropped_total > 0 {
                ui.collapsing(format!("Draws dropped over the run: {dropped_total}, by reason"), |ui| {
                    let mut rows: Vec<(&String, &u64)> = run.dropped.iter().collect();
                    rows.sort_by(|a, b| b.1.cmp(a.1));
                    egui::Grid::new("dropped").striped(true).show(ui, |ui| {
                        for (why, n) in rows.iter().take(30) {
                            ui.label(RichText::new(n.to_string()).monospace().color(HOT));
                            ui.label(*why);
                            ui.end_row();
                        }
                    });
                });
            }
            let live = run.is_live_game();
            // The wave report: how each wave64 compute program runs on 32-lane waves.
            let mut check_waves = false;
            ui.horizontal_wrapped(|ui| {
                if live
                    && ui
                        .button("Check wave64 programs")
                        .on_hover_text("The game translates each wave64 compute program again and tells how it runs on this GPU's 32-lane waves: exactly, approximately (some lanes give other results than on the original hardware), or not at all. Takes a while; the game keeps running.")
                        .clicked()
                {
                    check_waves = true;
                }
                if !run.waves.is_empty() || run.waves_done.is_some() {
                    let n = |v: &str| run.waves.values().filter(|w| w.verdict() == v).count();
                    let text = format!(
                        "{} wave64 compute programs{}: {} exact, {} APPROXIMATE, {} refused (draws dropped)",
                        run.waves.len(),
                        if run.waves_done.is_none() { " so far" } else { "" },
                        n("exact"),
                        n("APPROXIMATE"),
                        n("refused")
                    );
                    ui.label(RichText::new(text).color(if n("APPROXIMATE") + n("refused") > 0 { HOT } else { Color32::GRAY }));
                    ui.checkbox(&mut self.waves_only, "only these");
                }
            });
            if check_waves {
                run.command("waves");
            }
            ui.horizontal(|ui| {
                ui.label("Find:");
                ui.text_edit_singleline(&mut self.shader_filter);
                if !live {
                    ui.label(RichText::new("· the run is not live: code shown is what was asked while it was; nothing can be turned off").weak());
                } else if run.skip_works == Some(false) {
                    ui.label(RichText::new("· this layer build cannot turn shaders off (Diagnostics builds can)").weak());
                }
            });
            ui.separator();
            let mut ask: Option<String> = None;
            let mut toggle: Option<(String, bool)> = None;
            ui.columns(2, |cols| {
                // The list: failed and dropping first, then the rest.
                let drops = |hash: &str| run.dropped.iter().filter(|(why, _)| why.contains(hash)).map(|(_, n)| *n).sum::<u64>();
                let filter = self.shader_filter.to_ascii_lowercase();
                let mut list: Vec<(&String, &crate::live::ShaderInfo, u64)> = run
                    .shaders
                    .iter()
                    .filter(|(h, s)| filter.is_empty() || h.contains(&filter) || s.stage.to_ascii_lowercase().contains(&filter))
                    .filter(|(h, _)| !self.waves_only || run.waves.contains_key(*h))
                    .map(|(h, s)| (h, s, drops(h)))
                    .collect();
                let wave_rank = |h: &str| run.waves.get(h).map_or(3, |w| match w.verdict() {
                    "refused" => 0,
                    "APPROXIMATE" => 1,
                    _ => 2,
                });
                list.sort_by_key(|(h, s, d)| (s.state != "failed", wave_rank(h), std::cmp::Reverse(*d), s.state == "not yet", (*h).clone()));
                egui::ScrollArea::vertical().id_salt("shader list").show(&mut cols[0], |ui| {
                    egui::Grid::new("shaders").striped(true).num_columns(6).show(ui, |ui| {
                        for h in ["shader", "stage", "state", "wave64 on 32 lanes", "dropped draws", ""] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for (hash, s, d) in list.iter().take(2000) {
                            let picked = self.shader.as_deref() == Some(hash.as_str());
                            if ui.selectable_label(picked, RichText::new(*hash).monospace()).clicked() {
                                self.shader = Some((*hash).clone());
                                if !run.disasm.contains_key(*hash) && !self.asked.contains(*hash) {
                                    ask = Some((*hash).clone());
                                }
                            }
                            ui.label(&s.stage);
                            let color = match s.state.as_str() {
                                "failed" => HOT,
                                "translated" => Color32::GRAY,
                                _ => Color32::DARK_GRAY,
                            };
                            ui.label(RichText::new(&s.state).color(color)).on_hover_text(s.error.as_deref().unwrap_or(""));
                            match run.waves.get(*hash) {
                                Some(w) => {
                                    let v = w.verdict();
                                    ui.label(RichText::new(v).color(if v == "exact" { Color32::GRAY } else { HOT })).on_hover_text(w.how.as_deref().unwrap_or(&w.route));
                                }
                                None => {
                                    ui.label("");
                                }
                            }
                            ui.label(RichText::new(if *d > 0 { d.to_string() } else { String::new() }).monospace().color(HOT));
                            let off = run.skipped.contains(hash);
                            if live && ui.small_button(if off { "Turn on" } else { "Turn off" }).on_hover_text("Its draws are left out while the game runs").clicked() {
                                toggle = Some(((*hash).clone(), !off));
                            }
                            ui.end_row();
                        }
                    });
                });
                // The picked shader: its state and its original code.
                let ui = &mut cols[1];
                match self.shader.as_ref().and_then(|h| run.shaders.get(h).map(|s| (h, s))) {
                    None => {
                        ui.label("Click a shader to see its original code (AMD SP3 assembly) and its translation.");
                    }
                    Some((hash, s)) => {
                        ui.strong(format!("{hash} · {} · {} · {} bytes translated", s.stage, s.state, s.bytes));
                        if let Some(e) = &s.error {
                            ui.label(RichText::new(format!("Does not translate: {e}")).color(HOT));
                        }
                        if run.skipped.contains(hash) {
                            ui.label(RichText::new("Its draws are turned off now.").color(HOT));
                        }
                        if let Some(w) = run.waves.get(hash) {
                            let color = if w.verdict() == "exact" { Color32::GRAY } else { HOT };
                            ui.label(RichText::new(format!("Wave64 program on 32-lane waves: {}", w.verdict())).strong().color(color));
                            ui.label(format!("Translated by: {}", w.route));
                            if let Some(how) = &w.how {
                                ui.label(format!("How it runs: {how}"));
                            }
                            for r in &w.rewrites {
                                ui.label(format!("Rewritten by hand first: {r}"));
                            }
                            if let Some(e) = &w.error {
                                ui.label(RichText::new(format!("Refused: {e}")).color(HOT));
                            }
                            if w.verdict() != "exact" && live {
                                ui.label(RichText::new("Turn its draws off (in the list) and see whether the broken area changes.").weak());
                            }
                            ui.separator();
                        }
                        match run.disasm.get(hash) {
                            Some(text) => {
                                egui::ScrollArea::both().id_salt("shader code").show(ui, |ui| {
                                    ui.add(egui::Label::new(RichText::new(text).monospace().small()).extend());
                                });
                            }
                            None if live => {
                                ui.label("Asking the game for its code…");
                            }
                            None => {
                                ui.label(RichText::new("Its code was not asked for while the run was live.").weak());
                            }
                        }
                    }
                }
            });
            if let Some(h) = ask
                && run.command(&format!("disasm {h}"))
            {
                self.asked.insert(h);
            }
            if let Some((h, off)) = toggle {
                run.command(&format!("skip {h} {}", if off { "on" } else { "off" }));
            }
        });
        self.shaders_open = open;
    }
}

impl App {
    /// The runtime: functions the game called that the layer does not implement, and streaming.
    fn runtime_window(&mut self, ctx: &egui::Context, run: &Run) {
        let mut open = self.runtime_open;
        egui::Window::new("Runtime").open(&mut open).default_size([760.0, 520.0]).show(ctx, |ui| {
            ui.strong("Functions the game called that the layer does not implement");
            ui.label("Each returned a stand-in answer (0, or 'not implemented'). One called every frame is a likely cause of something missing or wrong in the game; the list is what to implement next.");
            if run.stubs.is_empty() {
                ui.label(RichText::new("None called (or the run is from a layer that does not tell them).").weak());
            } else {
                let mut rows: Vec<(&String, &u64)> = run.stubs.iter().collect();
                rows.sort_by(|a, b| b.1.cmp(a.1));
                egui::Grid::new("stubs").striped(true).num_columns(2).show(ui, |ui| {
                    ui.strong("calls");
                    ui.strong("function");
                    ui.end_row();
                    for (name, n) in rows {
                        ui.label(RichText::new(n.to_string()).monospace().color(HOT));
                        ui.label(RichText::new(name).monospace());
                        ui.end_row();
                    }
                });
            }
            ui.add_space(10.0);
            ui.strong("Streaming (DirectStorage), over the run");
            let sum = |key: &str| run.col(key).map(|c| c.iter().copied().filter(|v| v.is_finite()).sum::<f64>());
            match (sum("storage.requests"), sum("storage.read"), sum("storage.busy"), sum("storage.unpacked"), sum("storage.unpacked busy")) {
                (Some(req), Some(mb), Some(busy), Some(bc), Some(bc_ms)) if req > 0.0 => {
                    let seconds = run.t.last().copied().unwrap_or(1.0).max(1.0);
                    egui::Grid::new("storage").striped(true).num_columns(2).show(ui, |ui| {
                        for (label, value) in [
                            ("requests finished", format!("{req:.0} ({:.0} a second)", req / seconds)),
                            ("data written", format!("{mb:.0} MB ({:.1} MB a second)", mb / seconds)),
                            ("workers busy", format!("{:.1} s ({:.0} ms a second, over all workers)", busy / 1000.0, busy / seconds)),
                            ("textures decompressed", format!("{bc:.0} MB in {:.1} s of worker time", bc_ms / 1000.0)),
                        ] {
                            ui.label(label);
                            ui.label(RichText::new(value).monospace());
                            ui.end_row();
                        }
                    });
                    ui.label(RichText::new("Per frame: in each frame's numbers (Overview), the CSV and MCP.").weak());
                }
                _ => {
                    ui.label(RichText::new("No streaming recorded (or the run is from a layer that does not tell it).").weak());
                }
            }
        });
        self.runtime_open = open;
    }
}

impl App {
    /// What to fix first: the run's critical paths and stalls, ranked by what each is worth a frame. Worked out
    /// on a thread of its own from the run's files (seconds for a long run), the window going on meanwhile.
    /// A captured frame, in a window of its own: the game as it looked and what in the frame was not drawn as
    /// on the original hardware (left), the draws of what is picked there (middle), one draw in full (right).
    fn capture_window(&mut self, ctx: &egui::Context, run: &mut Run) {
        let mut ask = false;
        let builder = egui::ViewportBuilder::default().with_title("xprof · Frame capture").with_inner_size([1600.0, 1000.0]);
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("frame capture"), builder, |ui, _| {
            if ui.ctx().input(|i| i.viewport().close_requested()) {
                self.capture_open = false;
            }
            let captures = crate::capture::list(&run.dir);
            // The newest capture once it comes, unless one is picked.
            let newest = captures.last().map(|c| c.1.clone());
            let arrived = self.capture_wait.is_some_and(|n| captures.len() > n);
            if (arrived || self.capture.as_ref().is_none_or(|(p, _)| !p.starts_with(&run.dir)))
                && let Some(path) = &newest
                && let Ok(c) = crate::capture::load(path)
            {
                self.capture = Some((path.clone(), c));
                self.capture_op = None;
                self.capture_finding = None;
                self.capture_pixels_view = false;
                if arrived {
                    self.capture_wait = None;
                }
            }
            // The shown capture's pixel history, once it is there (it comes after the capture).
            if let Some((_, c)) = &self.capture
                && self.pixels.as_ref().is_none_or(|(f, p)| *f != c.frame || p.is_none())
            {
                let p = crate::capture::load_pixels(&run.dir, c.frame);
                if p.is_some() {
                    self.capture_pixels_view = true;
                }
                self.pixels = Some((c.frame, p));
            }
            let mut ask_pixel: Option<(f64, f64, f64)> = None;
            egui::Panel::top("capture bar").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if run.is_live_game()
                        && ui
                            .button(RichText::new("📷 Capture next frame").strong())
                            .on_hover_text("Stand where the problem shows, then capture: the game records its next whole frame (Diagnostics build)")
                            .clicked()
                    {
                        ask = true;
                        self.capture = None;
                    }
                    let shown = self.capture.as_ref().map_or("no capture yet".to_string(), |c| format!("frame {}", c.1.frame));
                    egui::ComboBox::from_id_salt("capture pick").selected_text(shown).show_ui(ui, |ui| {
                        for (n, path) in captures.iter().rev() {
                            if ui.selectable_label(false, format!("frame {n}")).clicked() {
                                match crate::capture::load(path) {
                                    Ok(c) => {
                                        self.capture = Some((path.clone(), c));
                                        self.capture_op = None;
                                        self.capture_finding = None;
                                    }
                                    Err(e) => self.error = e,
                                }
                            }
                        }
                    });
                    if let Some((_, c)) = &self.capture {
                        let draws = c.ops.iter().filter(|o| o.draw.is_some()).count();
                        ui.label(RichText::new(format!("{draws} draws and dispatches")).weak());
                    }
                    if let Some(e) = &run.capture_error {
                        ui.colored_label(HOT, e);
                    }
                });
            });
            let Some((_, c)) = self.capture.as_ref() else {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.heading("No frame captured yet");
                        ui.label("Stand where the picture is wrong, then press Capture next frame.");
                        ui.label(RichText::new("The game must run a build with frame capture in its sender.").weak());
                    });
                });
                return;
            };
            let approximate: std::collections::BTreeMap<String, &'static str> =
                run.waves.iter().filter(|(_, w)| w.verdict() != "exact").map(|(h, w)| (h.clone(), w.verdict())).collect();
            let findings = crate::capture::findings(c, &approximate);
            // Left: the picture, and what is wrong in it.
            egui::Panel::left("capture left").resizable(true).default_size(560.0).min_size(320.0).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("capture left scroll").show(ui, |ui| {
                    let shot = run.dir.join("shots").join(format!("capture-{}.png", c.frame));
                    let key = shot.display().to_string();
                    if shot.exists() && !self.pictures.contains_key(&key) {
                        let made = picture(ui.ctx(), &key, &[&shot]);
                        self.pictures.insert(key.clone(), made);
                    }
                    let traced = self.pixels.as_ref().filter(|(f, _)| *f == c.frame).and_then(|(_, p)| p.as_ref());
                    match self.pictures.get(&key) {
                        Some(Ok((tex, _))) => {
                            let w = ui.available_width();
                            let size = tex.size_vec2();
                            let r = ui.add(egui::Image::new((tex.id(), egui::vec2(w, w * size.y / size.x.max(1.0)))).sense(egui::Sense::click()));
                            if r.clicked()
                                && let Some(pos) = r.interact_pointer_pos()
                            {
                                let at = ((pos.x - r.rect.left()) / r.rect.width(), (pos.y - r.rect.top()) / r.rect.height());
                                self.pixel_pick = Some((f64::from(at.0.clamp(0.0, 1.0)), f64::from(at.1.clamp(0.0, 1.0))));
                            }
                            let mark = |uv: (f64, f64), color: Color32| {
                                let p = r.rect.left_top() + egui::vec2(uv.0 as f32 * r.rect.width(), uv.1 as f32 * r.rect.height());
                                ui.painter().circle_stroke(p, 7.0, egui::Stroke::new(2.0, Color32::BLACK));
                                ui.painter().circle_stroke(p, 6.0, egui::Stroke::new(2.0, color));
                            };
                            if let Some(p) = traced {
                                mark((p.u, p.v), Color32::from_rgb(90, 220, 120));
                            }
                            if let Some(uv) = self.pixel_pick {
                                mark(uv, Color32::WHITE);
                            }
                            if r.double_clicked() {
                                self.pick_big = true;
                            }
                            if ui
                                .selectable_label(self.pick_big, "🔎 Big picture to pick a pixel")
                                .on_hover_text("The picture large, zoomable (Ctrl + mouse wheel) and scrollable, to click the exact pixel")
                                .clicked()
                            {
                                self.pick_big = !self.pick_big;
                            }
                            ui.horizontal_wrapped(|ui| match self.pixel_pick {
                                Some(uv) if run.is_live_game() => {
                                    if ui
                                        .button(RichText::new("🔍 Trace this pixel").strong())
                                        .on_hover_text("Captures the next frame and, after every draw and dispatch, what the textures it writes hold at this spot: the draw that made it wrong. Keep the camera still.")
                                        .clicked()
                                    {
                                        ask_pixel = Some((uv.0, uv.1, f64::from(size.x / size.y.max(1.0))));
                                    }
                                }
                                Some(_) => {
                                    ui.label(RichText::new("The game is not running: tracing needs it live.").weak());
                                }
                                None => {
                                    ui.label(RichText::new("Click the picture where it looks wrong, then Trace this pixel.").weak());
                                }
                            });
                        }
                        _ => {
                            ui.label(RichText::new("No screenshot with this capture (the game's window was minimized?).").weak());
                        }
                    }
                    ui.add_space(8.0);
                    if let Some(p) = traced {
                        let steps = crate::capture::history(p);
                        let changed = steps.iter().filter(|s| s.changed).count();
                        let black = steps.iter().find(|s| s.went_black).map(|s| s.value.op);
                        let frame = egui::Frame::group(ui.style()).fill(if self.capture_pixels_view {
                            ui.visuals().selection.bg_fill.gamma_multiply(0.4)
                        } else {
                            ui.visuals().faint_bg_color
                        });
                        let r = frame
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new("This pixel (green ring), draw by draw").strong().color(Color32::from_rgb(90, 220, 120)));
                                ui.label(format!("{changed} draws changed it, in {} textures", steps.iter().map(|s| &s.value.texture).collect::<HashSet<_>>().len()));
                                if let Some(op) = black {
                                    ui.colored_label(HOT, format!("It went black at #{op}"));
                                }
                                if p.values.is_empty() {
                                    ui.label(RichText::new("No texture of the screen's shape was written there (or the history did not come).").weak());
                                }
                            })
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_text("Click to list them");
                        if r.clicked() {
                            self.capture_pixels_view = true;
                            self.capture_finding = None;
                        }
                    }
                    ui.heading(if findings.is_empty() { "Nothing found wrong in this frame" } else { "What is wrong in this frame" });
                    if run.waves.is_empty() {
                        ui.label(RichText::new("Tip: Shaders > Check wave64 programs first, and blocky areas show here too.").weak().small());
                    }
                    ui.add_space(4.0);
                    for (k, f) in findings.iter().enumerate() {
                        let picked = self.capture_finding == Some(k);
                        let frame = egui::Frame::group(ui.style()).fill(if picked { ui.visuals().selection.bg_fill.gamma_multiply(0.4) } else { ui.visuals().faint_bg_color });
                        let r = frame
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(f.title()).strong().color(HOT));
                                ui.label(if f.shaders.is_empty() { format!("{} draws", f.ops.len()) } else { format!("{} draws · {} shaders", f.ops.len(), f.shaders.len()) });
                            })
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_text(format!("{}\nClick to list these draws.", f.what));
                        if r.clicked() {
                            self.capture_finding = if picked { None } else { Some(k) };
                            self.capture_op = None;
                            self.capture_pixels_view = false;
                        }
                    }
                });
            });
            // The big picture, in the place of the draws: zoom and scroll to the exact pixel.
            if self.pick_big {
                let shot = run.dir.join("shots").join(format!("capture-{}.png", c.frame));
                let key = format!("{}|sharp", shot.display());
                if shot.exists() && !self.pictures.contains_key(&key) {
                    let made = picture(ui.ctx(), &key, &[&shot]);
                    self.pictures.insert(key.clone(), made);
                }
                egui::CentralPanel::default().show(ui, |ui| {
                    let Some(Ok((tex, _))) = self.pictures.get(&key) else {
                        ui.label("No screenshot with this capture.");
                        return;
                    };
                    let size = tex.size_vec2();
                    // Ctrl + mouse wheel (or a pinch) zooms.
                    let zoom = ui.input(|i| i.zoom_delta());
                    if zoom != 1.0 {
                        self.pick_scale = (self.pick_scale * zoom).clamp(0.25, 8.0);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.strong("Click the pixel to trace");
                        ui.add(egui::Slider::new(&mut self.pick_scale, 0.25..=8.0).logarithmic(true).text("zoom"));
                        for (label, s) in [("fit", 0.0), ("1:1", 1.0), ("4×", 4.0)] {
                            if ui.small_button(label).clicked() {
                                self.pick_scale = if s == 0.0 { (ui.available_width() / size.x).clamp(0.25, 8.0) } else { s };
                            }
                        }
                        ui.label(RichText::new("Ctrl + mouse wheel zooms · the wheel and the scroll bars move").weak());
                        if let Some(uv) = self.pixel_pick {
                            ui.label(format!("picked {} , {}", (uv.0 * f64::from(size.x)) as u32, (uv.1 * f64::from(size.y)) as u32));
                            if run.is_live_game() && ui.button(RichText::new("🔍 Trace this pixel").strong()).clicked() {
                                ask_pixel = Some((uv.0, uv.1, f64::from(size.x / size.y.max(1.0))));
                                self.pick_big = false;
                            }
                        }
                        if ui.button("Done").clicked() {
                            self.pick_big = false;
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::both().id_salt("big picture").auto_shrink([false, false]).show(ui, |ui| {
                        let r = ui.add(egui::Image::new((tex.id(), size * self.pick_scale)).sense(egui::Sense::click()));
                        if r.clicked()
                            && let Some(pos) = r.interact_pointer_pos()
                        {
                            let at = ((pos.x - r.rect.left()) / r.rect.width(), (pos.y - r.rect.top()) / r.rect.height());
                            self.pixel_pick = Some((f64::from(at.0.clamp(0.0, 1.0)), f64::from(at.1.clamp(0.0, 1.0))));
                        }
                        if let Some(uv) = self.pixel_pick {
                            // The picked pixel's own square, outlined, and a ring around it.
                            let px = r.rect.width() / size.x;
                            let corner = r.rect.left_top() + egui::vec2((uv.0 as f32 * size.x).floor() * px, (uv.1 as f32 * size.y).floor() * px);
                            let cell = egui::Rect::from_min_size(corner, egui::vec2(px.max(1.0), px.max(1.0)));
                            ui.painter().rect_stroke(cell.expand(1.0), 0.0, egui::Stroke::new(2.0, Color32::BLACK), egui::StrokeKind::Outside);
                            ui.painter().rect_stroke(cell, 0.0, egui::Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Outside);
                            ui.painter().circle_stroke(cell.center(), 10.0 + px, egui::Stroke::new(2.0, Color32::WHITE));
                        }
                    });
                });
                if let Some((u, v, aspect)) = ask_pixel {
                    run.capture_error = None;
                    self.capture_wait = Some(captures.len());
                    if !run.command(&format!("capture_pixel {u:.5} {v:.5} {aspect:.5}")) {
                        run.capture_error = Some("the game did not take the command".into());
                    }
                }
                return;
            }
            // Right: the picked draw in full.
            let mut open_shader = None;
            egui::Panel::right("capture right").resizable(true).default_size(520.0).min_size(320.0).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("capture right scroll").show(ui, |ui| {
                    match self.capture_op.and_then(|i| c.ops.get(i).map(|o| (i, o))) {
                        None => {
                            ui.add_space(20.0);
                            ui.label(RichText::new("Pick a draw in the middle to see what it draws into and what it reads.").weak());
                        }
                        Some((i, op)) => {
                            if let Some(t) = &op.text {
                                ui.heading(format!("#{i}"));
                                ui.label(t);
                            }
                            if let Some(d) = &op.draw {
                                ui.heading(format!("#{i} {}", d.kind.split_whitespace().next().unwrap_or("")));
                                ui.label(RichText::new(d.pipeline.as_deref().unwrap_or("no host pipeline")).weak());
                                ui.add_space(6.0);
                                for t in &d.targets {
                                    ui.label(format!("Draws into {}", t.text()));
                                }
                                if let Some(z) = &d.depth {
                                    ui.label(format!("Depth {}", z.text()));
                                }
                                ui.add_space(6.0);
                                ui.strong("Shaders");
                                for h in &d.shaders {
                                    ui.horizontal(|ui| {
                                        if ui.link(RichText::new(h).monospace()).on_hover_text("Open in Shaders: its code, turn its draws off").clicked() {
                                            open_shader = Some(h.clone());
                                        }
                                        if let Some(w) = run.waves.get(h) {
                                            let v = w.verdict();
                                            ui.label(RichText::new(format!("wave64 {v}")).color(if v == "exact" { Color32::GRAY } else { HOT }));
                                        }
                                    });
                                }
                                let after: Vec<&crate::capture::PixelValue> = self
                                    .pixels
                                    .as_ref()
                                    .filter(|(f, _)| *f == c.frame)
                                    .and_then(|(_, p)| p.as_ref())
                                    .map(|p| p.values.iter().filter(|v| v.op == i).collect())
                                    .unwrap_or_default();
                                if !after.is_empty() {
                                    ui.add_space(6.0);
                                    ui.strong("The traced pixel after this draw");
                                    for v in after {
                                        ui.horizontal(|ui| {
                                            pixel_swatch(ui, v);
                                            ui.label(format!("{} at {},{}: {}", v.texture, v.x, v.y, v.text()));
                                        });
                                    }
                                }
                                ui.add_space(6.0);
                                let bad: Vec<&crate::capture::Read> = d.reads.iter().filter(|r| r.stand_in.is_some()).collect();
                                ui.strong(format!("Reads {} views, {} of them stand-ins", d.reads.len(), bad.len()));
                                ui.checkbox(&mut self.capture_all_reads, "show every view, not only stand-ins");
                                let shown: Vec<&crate::capture::Read> = if self.capture_all_reads { d.reads.iter().collect() } else { bad };
                                for r in shown {
                                    let what = match (&r.stand_in, &r.texture) {
                                        (Some(s), _) => RichText::new(short_stand_in(s)).color(HOT),
                                        (None, Some(t)) => RichText::new(t.text()),
                                        (None, None) => RichText::new(r.what.chars().take(48).collect::<String>()).weak(),
                                    };
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&r.slot).monospace().small().weak());
                                        ui.label(what).on_hover_text(&r.what);
                                    });
                                }
                            }
                        }
                    }
                });
            });
            // Middle: the traced pixel's history, if asked; else the draws of the finding picked, else all of them.
            let traced = self.pixels.as_ref().filter(|(f, _)| *f == c.frame).and_then(|(_, p)| p.as_ref());
            if self.capture_pixels_view
                && let Some(p) = traced
            {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong("The traced pixel, after each draw that wrote a texture of the screen's shape");
                        if ui.small_button("show all draws").clicked() {
                            self.capture_pixels_view = false;
                        }
                    });
                    ui.checkbox(&mut self.capture_all_steps, "also the draws that left it as it was");
                    if p.full {
                        ui.colored_label(HOT, "The layer ran out of room for copies: the history stops early.");
                    }
                    ui.label(RichText::new("A swatch is the pixel's colour (its first three channels, 0..1). The first draw into each texture counts as a change.").weak().small());
                    ui.separator();
                    let steps: Vec<crate::capture::Step> = crate::capture::history(p).into_iter().filter(|s| self.capture_all_steps || s.changed).collect();
                    egui::ScrollArea::vertical().id_salt("pixel steps").auto_shrink([false, false]).show_rows(ui, 22.0, steps.len(), |ui, range| {
                        for s in &steps[range] {
                            let v = s.value;
                            ui.horizontal(|ui| {
                                pixel_swatch(ui, v);
                                let kind = c.ops.get(v.op).and_then(|o| o.draw.as_ref()).map_or("", |d| d.kind.split_whitespace().next().unwrap_or(""));
                                let mut text = RichText::new(format!("#{:<5} {kind:<9} {} {}x{}   {}", v.op, v.texture, v.w, v.h, v.text()));
                                if s.went_black {
                                    text = text.color(HOT);
                                } else if !s.changed {
                                    text = text.weak();
                                }
                                if ui.selectable_label(self.capture_op == Some(v.op), text).clicked() {
                                    self.capture_op = Some(v.op);
                                }
                                if s.went_black {
                                    ui.colored_label(HOT, "← went black here");
                                }
                            });
                        }
                    });
                });
            } else {
            egui::CentralPanel::default().show(ui, |ui| {
                let only: Option<&Vec<usize>> = self.capture_finding.and_then(|k| findings.get(k)).map(|f| &f.ops);
                ui.horizontal(|ui| {
                    match self.capture_finding.and_then(|k| findings.get(k)) {
                        Some(f) => {
                            ui.strong(f.title());
                            if ui.small_button("show all draws").clicked() {
                                self.capture_finding = None;
                            }
                        }
                        None => {
                            ui.strong("Every draw and dispatch");
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.capture_filter).hint_text("find a shader, target, format…").desired_width(220.0));
                    ui.checkbox(&mut self.capture_all_ops, "copies and waits too");
                });
                let filter = self.capture_filter.to_ascii_lowercase();
                let rows: Vec<usize> = (0..c.ops.len())
                    .filter(|&i| self.capture_all_ops || only.is_some() || c.ops[i].draw.is_some())
                    .filter(|i| only.is_none_or(|o| o.contains(i)))
                    .filter(|&i| filter.is_empty() || op_line(&c.ops[i]).to_ascii_lowercase().contains(&filter))
                    .collect();
                ui.label(RichText::new(format!("{} shown, in the order the game recorded them", rows.len())).weak().small());
                ui.separator();
                egui::ScrollArea::vertical().id_salt("capture ops").auto_shrink([false, false]).show_rows(ui, 20.0, rows.len(), |ui, range| {
                    for &i in &rows[range] {
                        let op = &c.ops[i];
                        let (text, bad) = op_row(op);
                        let mut rich = RichText::new(format!("#{i:<5} {text}"));
                        if bad {
                            rich = rich.color(HOT);
                        } else if op.draw.is_none() {
                            rich = rich.weak();
                        }
                        if ui.selectable_label(self.capture_op == Some(i), rich).clicked() {
                            self.capture_op = Some(i);
                        }
                    }
                });
            });
            }
            if let Some(h) = open_shader {
                self.shader = Some(h);
                self.shaders_open = true;
            }
            if let Some((u, v, aspect)) = ask_pixel {
                run.capture_error = None;
                self.capture_wait = Some(captures.len());
                if !run.command(&format!("capture_pixel {u:.5} {v:.5} {aspect:.5}")) {
                    run.capture_error = Some("the game did not take the command".into());
                }
            }
            if ask {
                self.capture_wait = Some(captures.len());
            }
        });
        if ask {
            run.capture_error = None;
            if !run.command("capture") {
                run.capture_error = Some("the game did not take the command".into());
            }
        }
    }

    /// This run (A) against another (B): the run summary's numbers side by side, the switches that differ, and the
    /// screenshots both have with what changed between them.
    fn compare_window(&mut self, ctx: &egui::Context, run: &Run) {
        let mut open = self.compare_open;
        egui::Window::new("Compare").open(&mut open).default_size([1300.0, 800.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("A: {}   against   B:", run.name));
                let label = self.compare_b.as_ref().map_or("pick a run".to_string(), |b| b.name.clone());
                egui::ComboBox::from_id_salt("compare b").selected_text(label).width(260.0).show_ui(ui, |ui| {
                    for (path, _) in self.runs.clone() {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                        if name != run.name && ui.selectable_label(false, &name).clicked() {
                            match Run::load(&path) {
                                Ok(r) => {
                                    self.compare_b = Some(r);
                                    self.compare_shot = None;
                                }
                                Err(e) => self.error = format!("{name}: {e}"),
                            }
                        }
                    }
                });
            });
            let Some(b) = self.compare_b.as_ref() else {
                ui.label("Pick run B. Runs made the same way with one switch changed show what that switch does.");
                return;
            };
            let (sa, sb) = (crate::mcp::summary(run, detail::BEFORE), crate::mcp::summary(b, detail::BEFORE));
            let (wa, wb) = (crate::mcp::switches(run), crate::mcp::switches(b));
            let only = |x: &[String], y: &[String]| x.iter().filter(|s| !y.contains(s)).cloned().collect::<Vec<_>>().join("  ");
            ui.label(format!("Switches only in A: {}", only(&wa, &wb)));
            ui.label(format!("Switches only in B: {}", only(&wb, &wa)));
            ui.separator();
            let shots = (crate::shots::list(&run.dir), crate::shots::list(&b.dir));
            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::CollapsingHeader::new("Numbers (from frame 60 on: loading left out)").default_open(true).show(ui, |ui| {
                    compare_table(ui, &sa, &sb);
                });
                ui.separator();
                self.compare_shots(ui, ctx, &shots.0, &shots.1);
            });
        });
        self.compare_open = open;
    }

    fn compare_shots(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, a: &[(String, std::path::PathBuf)], b: &[(String, std::path::PathBuf)]) {
        let both: Vec<(String, std::path::PathBuf, std::path::PathBuf)> =
            a.iter().filter_map(|(l, pa)| Some((l.clone(), pa.clone(), b.iter().find(|(m, _)| m == l)?.1.clone()))).collect();
        ui.strong("Screenshots");
        if both.is_empty() {
            ui.label(format!(
                "No screenshot has the same label in both runs (A has {}, B has {}). Take them at the same moment: with 📷 Screenshot, or launch_game's shots_at (an agent), which labels them by the second of the run.",
                a.len(),
                b.len()
            ));
            return;
        }
        if self.compare_shot.as_ref().is_none_or(|s| !both.iter().any(|x| &x.0 == s)) {
            self.compare_shot = Some(both[0].0.clone());
        }
        ui.horizontal_wrapped(|ui| {
            for (l, _, _) in &both {
                if ui.selectable_label(self.compare_shot.as_ref() == Some(l), l).clicked() {
                    self.compare_shot = Some(l.clone());
                }
            }
        });
        let Some((_, pa, pb)) = both.iter().find(|x| Some(&x.0) == self.compare_shot.as_ref()) else { return };
        let ka = pa.display().to_string();
        let kb = pb.display().to_string();
        let kd = format!("{ka}|{kb}");
        for (key, paths) in [(&ka, vec![pa]), (&kb, vec![pb]), (&kd, vec![pa, pb])] {
            if !self.pictures.contains_key(key) {
                let made = picture(ctx, key, &paths);
                self.pictures.insert(key.clone(), made);
            }
        }
        let width = (ui.available_width() / 3.0 - 8.0).max(100.0);
        ui.horizontal_top(|ui| {
            for (title, key) in [("A", &ka), ("B", &kb), ("What changed (red)", &kd)] {
                ui.vertical(|ui| {
                    ui.set_width(width);
                    match &self.pictures[key] {
                        Ok((tex, info)) => {
                            ui.label(format!("{title}: {info}"));
                            let size = tex.size_vec2();
                            ui.image((tex.id(), egui::vec2(width, width * size.y / size.x.max(1.0))));
                        }
                        Err(e) => {
                            ui.label(format!("{title}: {e}"));
                        }
                    }
                });
            }
        });
    }

    fn opportunities_window(&mut self, ctx: &egui::Context, run: &Run) {
        let mut open = self.opps_open;
        egui::Window::new("Opportunities").open(&mut open).default_size([1200.0, 700.0]).show(ctx, |ui| {
            ui.label("Everything on the frames' critical paths, added up: what a frame really waits for. A function or step here, made faster, makes frames shorter by up to its ms a frame. Stall causes are estimated from how much slower the frames with them are than frames without any stall.");
            let running = self.opps_running.load(std::sync::atomic::Ordering::Relaxed);
            ui.horizontal(|ui| {
                let n = run.t.len();
                let label = if running { "Working…".to_string() } else { format!("Analyze this run ({} frames)", n.saturating_sub(detail::BEFORE)) };
                if ui.add_enabled(!running && run.has_events(), egui::Button::new(label)).clicked() {
                    let (dir, slot, flag) = (run.dir.clone(), self.opps.clone(), self.opps_running.clone());
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let result = Run::load(&dir).map(|mut r| {
                            let to = r.t.len();
                            (r.name.clone(), crate::opportunities::analyze(&mut r, detail::BEFORE, to))
                        });
                        *slot.lock().unwrap() = Some(result.map_err(|e| e.to_string()));
                        flag.store(false, std::sync::atomic::Ordering::Relaxed);
                        ctx.request_repaint();
                    });
                }
                if !run.has_events() {
                    ui.label(RichText::new("Needs a run with spans (Diagnostics build, XPROF_SPANS=1).").weak());
                }
                for (k, label) in [("all", "All"), ("function", "Functions"), ("step", "Steps"), ("stall cause", "Stall causes"), ("spikes", "Spikes")] {
                    ui.selectable_value(&mut self.opps_kind, k, label);
                }
            });
            let slot = self.opps.lock().unwrap();
            match slot.as_ref() {
                None => {
                    ui.label(RichText::new("Not analysed yet.").weak());
                }
                Some(Err(e)) => {
                    ui.colored_label(HOT, e);
                }
                Some(Ok((_, report))) if self.opps_kind == "spikes" => {
                    ui.label(format!(
                        "{} spikes: frames of {:.0} ms or more (100 ms, and twice the median slow frame). Each row: a step that takes longer on a spike's critical path than on the other slow frames' paths, by how much a spike on average; the frame it added most to.",
                        report.spike_frames.len(),
                        report.spike_ms
                    ));
                    let mut go = None;
                    egui::ScrollArea::both().show(ui, |ui| {
                        egui::Grid::new("spikes").striped(true).num_columns(6).show(ui, |ui| {
                            for h in ["ms more a spike", "in spikes", "what", "where", "worst", ""] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for s in report.spikes.iter().filter(|s| s.extra_ms >= 0.5).take(150) {
                                ui.label(RichText::new(format!("{:.1}", s.extra_ms)).monospace().color(if s.extra_ms >= 10.0 { HOT } else { Color32::GRAY }));
                                ui.label(RichText::new(format!("{} of {}", s.spikes, report.spike_frames.len())).monospace());
                                ui.label(RichText::new(&s.what).color(domain_color(s.domain)));
                                ui.label(RichText::new(&s.place).monospace());
                                ui.label(RichText::new(format!("frame {} (+{:.0} ms)", s.worst.0, s.worst.1)).monospace());
                                if ui.small_button("Show").on_hover_text("Select that frame below").clicked() {
                                    go = Some(s.worst.0);
                                }
                                ui.end_row();
                            }
                        });
                    });
                    if let Some(i) = go {
                        self.selected = Some(i);
                        self.follow = false;
                        let half = self.shown as f64 / 2.0;
                        self.jump = Some(((i as f64 - half).max(0.0), i as f64 + half));
                    }
                }
                Some(Ok((name, report))) => {
                    ui.label(format!(
                        "Run {name}: {} frames slower than the goal, {:.1} ms on average ({} frames at the goal left out: their spare time is only pacing).",
                        report.frames, report.mean_frame_ms, report.at_goal
                    ));
                    egui::ScrollArea::both().show(ui, |ui| {
                        egui::Grid::new("opportunities").striped(true).num_columns(7).show(ui, |ui| {
                            for h in ["ms a frame", "% of a frame", "in frames", "kind", "what", "where", "detail"] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            let kind = self.opps_kind;
                            for o in report.items.iter().filter(|o| kind == "all" || o.kind == kind).filter(|o| o.ms_per_frame >= 0.05).take(150) {
                                let pct = o.ms_per_frame / report.mean_frame_ms.max(1e-9) * 100.0;
                                ui.label(RichText::new(format!("{:.2}", o.ms_per_frame)).monospace().color(if pct >= 10.0 { HOT } else { Color32::GRAY }));
                                ui.label(RichText::new(format!("{pct:.1}%")).monospace());
                                ui.label(RichText::new(format!("{:.0}%", o.frames as f64 / report.frames.max(1) as f64 * 100.0)).monospace());
                                ui.label(o.kind);
                                ui.label(RichText::new(&o.what).color(domain_color(o.domain)));
                                ui.label(RichText::new(&o.place).monospace());
                                ui.label(&o.note);
                                ui.end_row();
                            }
                        });
                    });
                }
            }
        });
        self.opps_open = open;
    }
}

/// The numbers of two run summaries (as `mcp::summary` makes them) side by side; frame times coloured by which is
/// better.
fn compare_table(ui: &mut egui::Ui, a: &serde_json::Value, b: &serde_json::Value) {
    // (label, path into the summary, Some(higher is better) to colour)
    let mut rows: Vec<(String, Vec<String>, Option<bool>)> = vec![
        ("Frames per second".into(), vec!["fps".into()], Some(true)),
        ("Frame time, median (ms)".into(), vec!["frame_ms".into(), "median".into()], Some(false)),
        ("Frame time, p95 (ms)".into(), vec!["frame_ms".into(), "p95".into()], Some(false)),
        ("Frame time, p99 (ms)".into(), vec!["frame_ms".into(), "p99".into()], Some(false)),
        ("Slowest frame (ms)".into(), vec!["frame_ms".into(), "max".into()], Some(false)),
        ("Frames over 100 ms (%)".into(), vec!["frames_over_100ms_pct".into()], Some(false)),
        ("Game's memory at the end (MB)".into(), vec!["memory_mb_last".into(), "private".into()], None),
    ];
    for (group, stat) in [("system", "mean"), ("counters", "mean")] {
        let mut keys: Vec<String> = Vec::new();
        for s in [a, b] {
            for k in s.get(group).and_then(|g| g.as_object()).into_iter().flat_map(|o| o.keys()) {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
        }
        rows.extend(keys.into_iter().map(|k| (format!("{k}, {stat}"), vec![group.to_string(), k, stat.to_string()], None)));
    }
    let get = |v: &serde_json::Value, path: &[String]| path.iter().try_fold(v, |v, k| v.get(k)).and_then(|v| v.as_f64());
    egui::Grid::new("compare numbers").striped(true).num_columns(5).show(ui, |ui| {
        for h in ["", "A", "B", "B − A", ""] {
            ui.strong(h);
        }
        ui.end_row();
        for (label, path, higher) in rows {
            let (x, y) = (get(a, &path), get(b, &path));
            if x.is_none() && y.is_none() {
                continue;
            }
            ui.label(label);
            let show = |v: Option<f64>| v.map_or("–".to_string(), |v| format!("{v:.2}"));
            ui.label(show(x));
            ui.label(show(y));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let d = y - x;
                    let pct = if x.abs() > 1e-9 { format!(" ({:+.1} %)", d / x.abs() * 100.0) } else { String::new() };
                    let text = format!("{d:+.2}{pct}");
                    // Differences under 2 % are run-to-run noise: not coloured.
                    let color = match higher {
                        Some(h) if (d / x.abs().max(1e-9)).abs() > 0.02 => Some(if (d > 0.0) == h { Color32::from_rgb(110, 200, 110) } else { HOT }),
                        _ => None,
                    };
                    match color {
                        Some(c) => ui.colored_label(c, text),
                        None => ui.label(text),
                    };
                }
                _ => {
                    ui.label("");
                }
            }
            ui.label("");
            ui.end_row();
        }
    });
}

/// One picture, or (two paths) the picture of their differences, as a texture with a line about it.
fn picture(ctx: &egui::Context, key: &str, paths: &[&std::path::PathBuf]) -> Result<(egui::TextureHandle, String), String> {
    let first = crate::shots::load(paths[0])?;
    let (img, info) = match paths.get(1) {
        None => {
            let (light, white) = crate::shots::brightness(&first);
            let info = format!("{}x{}, brightness {light:.0}{}", first.w, first.h, if white > 20.0 { format!(", {white:.0} % near white") } else { String::new() });
            (first, info)
        }
        Some(p) => {
            let second = crate::shots::load(p)?;
            let d = crate::shots::diff(&first, &second).ok_or(format!("sizes differ: {}x{} and {}x{}", first.w, first.h, second.w, second.h))?;
            let info = format!("{:.1} % of pixels changed (mean difference {:.1})", d.changed_pct, d.mean);
            (d.image, info)
        }
    };
    let color = egui::ColorImage::from_rgb([img.w as usize, img.h as usize], &img.rgb);
    // (a key ending in `|sharp`: shown zoomed, each pixel a square)
    let options = if key.ends_with("|sharp") { egui::TextureOptions::NEAREST } else { egui::TextureOptions::LINEAR };
    Ok((ctx.load_texture(key, color, options), info))
}

/// An operation of a captured frame in one line: a draw's kind, pipeline, first target, shaders and stand-ins;
/// any other's text.
fn op_line(op: &crate::capture::Op) -> String {
    if let Some(t) = &op.text {
        return t.clone();
    }
    let Some(d) = &op.draw else { return String::new() };
    let target = d.targets.first().or(d.depth.as_ref()).map(|t| format!(" → {} {}", t.id, t.text())).unwrap_or_default();
    let stand = d.reads.iter().filter(|r| r.stand_in.is_some()).count();
    format!(
        "{} {}{target} [{}]{}",
        d.kind,
        d.pipeline.as_deref().unwrap_or("?"),
        d.shaders.join(" "),
        if stand > 0 { format!(" ⚠ {stand} stand-in") } else { String::new() }
    )
}

/// A captured operation as a short row: what it is, what it draws into, how many of its reads are stand-ins;
/// and whether it is one of the things drawn otherwise than on the original hardware.
fn op_row(op: &crate::capture::Op) -> (String, bool) {
    if let Some(t) = &op.text {
        return (t.chars().take(90).collect(), t.starts_with("DROPPED"));
    }
    let Some(d) = &op.draw else { return (String::new(), false) };
    let kind = d.kind.split_whitespace().next().unwrap_or("");
    let into = match (d.targets.first(), &d.depth) {
        (Some(t), _) => format!(" → {}", t.text()),
        (None, Some(z)) => format!(" → depth {}", z.text()),
        _ => String::new(),
    };
    let more = if d.targets.len() > 1 { format!(" +{}", d.targets.len() - 1) } else { String::new() };
    let black = d.reads.iter().filter(|r| r.stand_in.as_deref().is_some_and(|s| s.starts_with("null"))).count();
    let grey = d.reads.iter().filter(|r| r.stand_in.as_deref().is_some_and(|s| s.starts_with("grey"))).count();
    let mut flags = String::new();
    if black > 0 {
        flags.push_str(&format!("   ⚠ {black} black"));
    }
    if grey > 0 {
        flags.push_str(&format!("   ⚠ {grey} grey"));
    }
    (format!("{kind:<9}{into}{more}{flags}"), black + grey > 0)
}

/// A stand-in in a few words.
fn short_stand_in(s: &str) -> &'static str {
    if s.starts_with("grey") {
        "GREY stand-in: texture not loaded yet"
    } else if s.contains("upload") {
        "BLACK: texture still uploading"
    } else if s.contains("could not make") {
        "BLACK: view the layer cannot make"
    } else {
        "stand-in"
    }
}

/// A small square of a traced pixel's colour.
fn pixel_swatch(ui: &mut egui::Ui, v: &crate::capture::PixelValue) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
    match v.colour() {
        Some([red, green, blue]) => {
            ui.painter().rect_filled(r, 2.0, Color32::from_rgb(red, green, blue));
            ui.painter().rect_stroke(r, 2.0, egui::Stroke::new(1.0, Color32::GRAY), egui::StrokeKind::Inside);
        }
        None => {
            ui.painter().rect_stroke(r, 2.0, egui::Stroke::new(1.0, Color32::DARK_GRAY), egui::StrokeKind::Inside);
        }
    }
}
