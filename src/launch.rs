//! The game started by xprof (for agents, through `xprof mcp`): with chosen switches, its output kept with the run,
//! screenshots at set seconds, stopped after a set time. Two launches that differ only in a switch are an A/B test.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

pub struct Launch {
    pub exe: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// `VAR=value` each.
    pub switches: Vec<(String, String)>,
    /// Stop the game after this many seconds of the run (none: it runs until closed).
    pub seconds: Option<f64>,
    /// Screenshots at these seconds of the run, labelled `at-<s>s`.
    pub shots_at: Vec<f64>,
}

pub struct Game {
    child: Child,
    pub pid: u32,
    pub started: Instant,
    pub log: PathBuf,
    /// The run it is recorded in, once it connected.
    pub run: Option<PathBuf>,
    pub run_started: Option<Instant>,
    pub exit: Option<String>,
    /// What happened to each scripted shot.
    pub shots: Vec<String>,
}

pub static GAME: Mutex<Option<Game>> = Mutex::new(None);

/// `VAR=value` pairs from text: one a line or space separated; `#` starts a comment (as in a settings file).
pub fn parse_switches(text: &str) -> Vec<(String, String)> {
    let mut words = Vec::new();
    for line in text.lines() {
        let (mut word, mut quoted) = (String::new(), false);
        for c in line.chars() {
            match c {
                '"' => quoted = !quoted,
                '#' if !quoted => break,
                c if c.is_whitespace() && !quoted => words.extend((!word.is_empty()).then(|| std::mem::take(&mut word))),
                c => word.push(c),
            }
        }
        words.extend((!word.is_empty()).then_some(word));
    }
    words.into_iter().filter_map(|w| w.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect()
}

/// Starts the game. xprof has to be listening (the window, or this process: it starts listening if no window is).
pub fn start(l: Launch) -> Result<String, String> {
    let mut game = GAME.lock().unwrap();
    if let Some(g) = game.as_mut()
        && g.exit.is_none()
        && g.child.try_wait().ok().flatten().is_none()
    {
        return Err(format!("the game started earlier is still running (process {}): stop_game first", g.pid));
    }
    let logs = crate::live::xprof_dir().join("logs");
    std::fs::create_dir_all(&logs).map_err(|e| e.to_string())?;
    let log = logs.join(format!("{}.txt", SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()));
    let out = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let mut cmd = Command::new(&l.exe);
    cmd.args(&l.args).env("XPROF", "1").stdout(Stdio::from(out.try_clone().map_err(|e| e.to_string())?)).stderr(Stdio::from(out));
    for (k, v) in &l.switches {
        cmd.env(k, v);
    }
    if let Some(dir) = &l.cwd {
        cmd.current_dir(dir);
    }
    let child = cmd.spawn().map_err(|e| format!("{}: {e}", l.exe))?;
    let pid = child.id();
    *game = Some(Game { child, pid, started: Instant::now(), log: log.clone(), run: None, run_started: None, exit: None, shots: Vec::new() });
    drop(game);
    let since = SystemTime::now();
    std::thread::spawn(move || watch(since, l.seconds, l.shots_at));
    Ok(format!("started process {pid}; its output goes to {}", log.display()))
}

/// Finds the game's run, takes the scripted shots, stops it on time, and keeps its output with the run.
fn watch(since: SystemTime, seconds: Option<f64>, mut shots_at: Vec<f64>) {
    shots_at.sort_by(f64::total_cmp);
    let mut shots_at = std::collections::VecDeque::from(shots_at);
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let mut guard = GAME.lock().unwrap();
        let Some(g) = guard.as_mut() else { return };
        if let Ok(Some(status)) = g.child.try_wait() {
            g.exit = Some(status.to_string());
            if let Some(run) = &g.run {
                std::fs::copy(&g.log, run.join("stdout.txt")).ok();
            }
            return;
        }
        if g.run.is_none() {
            // The newest run made after the launch.
            g.run = crate::live::saved()
                .into_iter()
                .map(|r| r.0)
                .find(|p| std::fs::metadata(p).and_then(|m| m.created()).is_ok_and(|c| c >= since));
            if g.run.is_some() {
                g.run_started = Some(Instant::now());
            }
            continue;
        }
        let (Some(run), Some(t0)) = (g.run.clone(), g.run_started) else { continue };
        let t = t0.elapsed().as_secs_f64();
        if seconds.is_some_and(|s| t >= s) {
            g.child.kill().ok();
            continue;
        }
        if shots_at.front().is_some_and(|&s| t >= s) {
            let s = shots_at.pop_front().unwrap();
            let pid = run_pid(&run).unwrap_or(g.pid);
            drop(guard);
            let label = format!("at-{s}s");
            let what = match crate::shots::take(&run, pid, &label) {
                Ok(p) => format!("{label}: {}", p.display()),
                Err(e) => format!("{label}: not taken ({e})"),
            };
            if let Some(g) = GAME.lock().unwrap().as_mut() {
                g.shots.push(what);
            }
        }
    }
}

/// The process that sent a run (the layer: the window is its own).
pub fn run_pid(run: &std::path::Path) -> Option<u32> {
    use std::io::BufRead;
    let line = std::io::BufReader::new(std::fs::File::open(run.join("frames.jsonl")).ok()?).lines().next()?.ok()?;
    let v: serde_json::Value = serde_json::from_str(&line).ok()?;
    v.get("hello")?.get("pid")?.as_u64().map(|p| p as u32)
}

pub fn stop() -> Result<String, String> {
    let mut game = GAME.lock().unwrap();
    let g = game.as_mut().ok_or("no game was started")?;
    if g.exit.is_some() {
        return Ok(format!("the game had already closed ({})", g.exit.as_deref().unwrap_or("")));
    }
    g.child.kill().map_err(|e| e.to_string())?;
    Ok(format!("stopped process {}", g.pid))
}

#[cfg(test)]
mod tests {
    #[test]
    fn switches_from_text() {
        let s = super::parse_switches("# comment\nGAME_A=1   # why\nGAME_B=\"x y\" GAME_C=2\n");
        assert_eq!(s, vec![("GAME_A".into(), "1".into()), ("GAME_B".into(), "x y".into()), ("GAME_C".into(), "2".into())]);
    }
}
