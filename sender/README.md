# xprof-sender

The game side of [xprof](../README.md): send frames, spans, waits and samples from your D3D12 renderer to the
xprof profiler. No dependencies besides `windows-sys`; nothing ever blocks your game.

```toml
[dependencies]
xprof-sender = { git = "https://github.com/KetcappDev/xprof" }
```

```rust
use xprof_sender as xprof;

// Once at start (does nothing unless the game runs with XPROF=1):
xprof::start(xprof::Config::new("myengine", 60.0, vec![
    xprof::Series::new("frame.ms", "Frame time", "ms"),
    xprof::Series::new("split.cpu", "CPU: recording", "ms").hint("fewer draws, more threads"),
    xprof::Series::new("split.gpu", "GPU", "ms"),
]).parts("split").stack(&["split.cpu", "split.gpu"]).switches("MYENGINE_"));

// Around steps, waits and wakes (with XPROF_SPANS=1):
let _s = xprof::span("record shadows");
let _w = xprof::wait_gpu(fence_address, value);
xprof::wake(xprof::addr(&my_condvar));

// Right after Present, this frame's numbers in the series' order:
xprof::frame(&[frame_ms, cpu_ms, gpu_ms]);
```

| Call | What xprof does with it |
|---|---|
| `start(Config)` | the run's series, labels, hints, switches (Compare diffs them) |
| `frame(&[values])` | one bar per frame; marks the present for the critical path |
| `span(name)` | a step on this thread (nests) |
| `wait(object)` / `wake(object)` | blocking and releasing: the critical path follows a wait to the thread whose wake ended it |
| `wait_gpu(fence, value)` | a GPU fence wait |
| `poll`, `kernel`, `calls` | spinning, OS calls, calls into a translation layer |
| `dropped(why)`, `shader(...)` | the Shaders window: failed shaders, dropped draws |
| `send_line(json)`, `Config::commands` | the extras: frame capture, pixel history, shader code (see the integration guide) |

With `XPROF_SPANS=1` a sampler thread also samples the busiest threads (default 8, about 1000 times a second;
`Config::sampling`), and every thread that calls `sample_this_thread()`. Ship your PDBs next to the exe and
xprof names functions and source lines.

Try it without an engine: run xprof, then

```powershell
$env:XPROF = "1"; $env:XPROF_SPANS = "1"; cargo run --release -p xprof-sender --example demo
```

The full protocol, for anything the crate does not cover: [docs/INTEGRATION.md](../docs/INTEGRATION.md).

## License

MIT OR Apache-2.0 ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)), unlike the xprof program (GPL-3.0):
your engine can compile this crate in with no obligation.
