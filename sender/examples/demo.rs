//! A pretend game loop that sends what a real renderer would: run xprof, then
//!
//!     $env:XPROF = "1"; $env:XPROF_SPANS = "1"; cargo run --release -p xprof-sender --example demo
//!
//! Each frame the main thread updates, hands rendering to three workers of a pool, waits for them,
//! "submits", waits for the GPU fence and presents. Every 90th frame one worker takes far longer: a spike, and
//! xprof's critical path shows which worker and which step, and the samples which function and line.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use xprof_sender as xprof;

/// Real CPU work for the sampler to find (functions of their own, so they have names).
#[inline(never)]
fn shade(n: u64) -> u64 {
    let mut x = n;
    for i in 0..n * 50_000 {
        x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(i));
    }
    x
}

#[inline(never)]
fn cull(n: u64) -> u64 {
    shade(n / 2)
}

/// The workers' finish line: how many are done this frame.
struct Done {
    count: Mutex<u32>,
    all: Condvar,
}

/// A worker of the pool: renders its part of each frame it is handed.
fn worker(w: u64, frames: std::sync::mpsc::Receiver<u64>, done: Arc<Done>) {
    for n in frames {
        {
            let _s = xprof::span("cull");
            cull(4);
        }
        {
            let _s = xprof::span("record draws");
            shade(if n % 90 == 45 && w == 1 { 200 } else { 6 });
        }
        if w == 2 && n % 30 == 0 {
            xprof::dropped("shader 3f1c61d954b46f31: not translated yet");
        }
        *done.count.lock().unwrap() += 1;
        xprof::wake(xprof::addr(&*done));
        done.all.notify_one();
    }
}

fn main() {
    let on = xprof::start(
        xprof::Config::new(
            "demo",
            60.0,
            vec![
                xprof::Series::new("frame.ms", "Frame time", "ms"),
                xprof::Series::new("split.cpu", "CPU: update and record", "ms").hint("fewer draws, more workers"),
                xprof::Series::new("split.gpu", "Waiting for the GPU", "ms").hint("lower resolution or effects"),
                xprof::Series::new("draws", "Draws", ""),
            ],
        )
        .parts("split")
        .stack(&["split.cpu", "split.gpu"])
        .meta("Scene", "demo")
        .switches("DEMO_"),
    );
    println!("xprof: {}", if on { "connected" } else { "not connected (run xprof, set XPROF=1)" });

    let done = Arc::new(Done { count: Mutex::new(0), all: Condvar::new() });
    let pool: Vec<Sender<u64>> = (0..3u64)
        .map(|w| {
            let (tx, rx) = channel();
            let done = done.clone();
            std::thread::Builder::new().name(format!("worker-{w}")).spawn(move || worker(w, rx, done)).unwrap();
            tx
        })
        .collect();
    let fence = 0u64; // stands in for an ID3D12Fence: its address names it
    let mut last = Instant::now();
    for n in 0..1800u64 {
        let frame_start = Instant::now();
        {
            let _s = xprof::span("update");
            shade(3);
        }
        // Rendering on the pool's three workers, one of them slow now and then.
        {
            let _s = xprof::span("record");
            *done.count.lock().unwrap() = 0;
            for w in &pool {
                w.send(n).unwrap();
            }
            let _w = xprof::wait(xprof::addr(&*done));
            let mut count = done.count.lock().unwrap();
            while *count < 3 {
                count = done.all.wait(count).unwrap();
            }
        }
        let cpu = frame_start.elapsed().as_secs_f64() * 1000.0;
        {
            let _s = xprof::span("submit");
            shade(1);
        }
        // The GPU: a fence wait (here a sleep standing in for it).
        let gpu_start = Instant::now();
        {
            let _w = xprof::wait_gpu(xprof::addr(&fence), n + 1);
            std::thread::sleep(Duration::from_millis(6));
        }
        let gpu = gpu_start.elapsed().as_secs_f64() * 1000.0;
        {
            let _s = xprof::span("present");
            std::thread::sleep(Duration::from_micros(300));
        }
        let frame_ms = last.elapsed().as_secs_f64() * 1000.0;
        last = Instant::now();
        xprof::frame(&[frame_ms, cpu, gpu, (2500 + (n % 7) * 120) as f64]);
    }
}
