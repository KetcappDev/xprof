<p align="center"><img src="docs/banner.svg" alt="xprof: live frame profiler for D3D12, in Rust" width="100%"></p>

<p align="center"><b>xprof by KetcappDev</b> · GPL-3.0 · <a href="sender">xprof-sender</a> is MIT/Apache-2.0</p>

A live frame profiler for D3D12 renderers and translation layers written in Rust, on Windows. Your program
sends its numbers while it runs; xprof shows every frame, takes a clicked one apart down to functions and
source lines, keeps every run to look at later, and lets agents ask the same questions over MCP.

xprof knows nothing about your engine: the first message names the series, labels and hints. In Rust, add the
[`xprof-sender`](sender) crate: `start` once, `frame` after each present, `span`, `wait` and `wake` around your
work, and a sampler thread comes with it (`cargo run --release -p xprof-sender --example demo` shows it all on a
pretend game loop). Anything else speaks the same protocol: [docs/INTEGRATION.md](docs/INTEGRATION.md).

**Status: early (v0.2).** Frames, the critical path, spikes, sampling with function names and source lines,
Compare and the MCP tools are tested end to end. Frame capture, pixel history and the wave check need more from
your engine (see the guide) and have been used with one engine so far: reports are welcome.

## What it shows

- **Frames**: one stacked bar per frame (its parts as you declare them), memory and load on the same axis.
- **A clicked frame**, in tabs:
  - **Overview**: your counters against the 60 frames before, the longest stall, the critical path in a line.
  - **Critical path**: from the present back in time, what each thread did and who released each wait. Only
    work on this path can make the frame shorter.
  - **What grew**, **Hierarchy** (per thread: your code / the application / waits / Windows), **By self time**,
    **Threads** (timeline; click a box for every time it happened).
  - **Copy-back & transfers**: stalls with their cause, GPU-written buffers read back and uploads.
- **Opportunities**: over a whole run, what lies on the critical path per frame (steps, functions with their
  hottest source line) and what each stall cause costs, ranked by milliseconds a frame. **Spikes**: what the
  frames of 100 ms and more spend longer on than the other slow frames, with the worst frame one click away.
- **Shaders**: compile or translation state, failed shaders and dropped draws first, each shader's original code,
  and turning a shader's draws off and on while the game runs.
- **Wave check**: how each shader written for another wave size runs on this GPU: exactly, approximately (blocky
  or tiled errors) or not at all.
- **Frame capture**: one frame's draws and dispatches in order, with pipeline, shaders, targets and every view
  they read. Findings in plain words first: textures shown black or grey because a stand-in was read, dropped
  draws, approximate shaders. **Pixel history**: click the screenshot (zoom in to the exact pixel) and trace it:
  the next frame is captured with that pixel after every draw, so the draw that made it wrong is the one where
  it changes.
- **Windows' counters**, read by xprof itself (any GPU vendor): GPU busy, the game's VRAM and GPU memory spilled
  into system RAM, VRAM on the card, page-ins, page faults, free RAM, CPU.
- **Screenshots** and **Compare**: two runs side by side, every number, the switches that differ, and the
  screenshots both have with the changed pixels marked.
- **Runtime**: functions the application called that are not implemented; streaming (DirectStorage).
- Names for wait objects and functions from PDBs, and for code without symbols from the image's unwind tables.

## Download

Windows x64: the zip under [Releases](../../releases) (built on GitHub from this source; its SHA-256 beside it).
The exe is not code-signed, so Windows SmartScreen may say "unknown publisher" the first time: More info, then
Run anyway. Nothing to install: unzip and run `xprof.exe`.

## Use

```
xprof                         listen for the game (127.0.0.1:4241), show it live, open saved runs
xprof <run folder>            open a saved run (%LOCALAPPDATA%\xprof\runs); --capture opens its frame capture
xprof report <run> [frame…]   a frame's analysis as text (default: the 3 slowest)
xprof export <run> [out.csv]  one row per frame: counters, stalls, copy-back, critical path
xprof mcp                     MCP server on stdin/stdout
```

Start the game with `XPROF=1` (frames) and `XPROF_SPANS=1` (everything inside them).

### MCP

```powershell
claude mcp add xprof -- "<path>\xprof.exe" mcp
```

Tools: `list_runs`, `run_summary`, `slow_frames`, `get_frame`, `slowest_near`, `stall_breakdown`,
`compare_runs`, `opportunities`, `list_shaders`, `shader_code`, `list_stubs`, `get_capture`. They read the saved
runs, the live one included.

Agents can make runs too: `launch_game` starts your exe with its arguments, working folder and switches (text,
or a file of `VAR=value` lines), stops it after `seconds`, and takes screenshots at `shots_at` seconds
(labelled `at-<s>s`). `game_status`, `screenshot` and `stop_game` follow it; `check_waves`, `capture_frame` and
`trace_pixel` ask the running game. Two launches that differ in one switch, then `compare_runs`, is an A/B test
with pictures: whether the switch is faster, and whether it changed what is drawn. xprof records the run itself
when no xprof window is open. The game's window must not be minimized for screenshots.

## Build

```powershell
cargo build --release
```

To publish a binary, build it with `build-release.ps1`: it replaces the build machine's folders in the paths
Rust keeps inside the exe (for panic messages) with neutral names, and checks that none are left.

## License

**xprof by KetcappDev.** The xprof program is licensed under the [GNU GPL v3.0 or later](LICENSE), with one
additional term ([NOTICE](NOTICE)): copies and modified versions keep the credit "xprof by KetcappDev" with a
link to this repository, in their README and on the screen xprof shows while it waits for a game. You may use,
change and share it, also commercially; what you distribute must stay open under the same license.

The [`xprof-sender`](sender) crate, which your engine compiles in, is MIT OR Apache-2.0 instead
([sender/LICENSE-MIT](sender/LICENSE-MIT), [sender/LICENSE-APACHE](sender/LICENSE-APACHE)): integrating it puts no
obligation on your engine.

Contributions are accepted under the license of the part they change.
