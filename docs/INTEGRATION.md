# Integrating xprof into a D3D12 renderer

xprof knows nothing about your engine. Your program sends what it measures, and the first message says what
those numbers are called. This guide covers the sender: what to send, when, and where to hook it into a
D3D12 renderer or translation layer. Agents can follow it step by step; every section says what xprof does
with the data, so you can stop at any level.

**In Rust, start with the [`xprof-sender`](../sender) crate**: it does the connection, the queues, levels 1 and 2
(frames, spans, waits, wakes) and the sampler, and gives you `send_line` and a command handler for level 3.
This guide is then the reference for what each call means, and for everything level 3 needs from your engine.

| Level | You send | xprof shows |
|---|---|---|
| 1. Frames | `hello` + one `f` line per present | frame chart, your counters, run summary, Compare, Opportunities (partly) |
| 2. Events | `e` batches: spans, waits, wakes, samples | each frame taken apart: critical path, hierarchy, threads, functions and lines, Spikes |
| 3. Extras | shaders, dropped draws, a few commands | Shaders window, live shader skip, wave report, Frame capture, pixel history |

## The connection

- TCP to `127.0.0.1:4241`, where xprof listens. One JSON object a line, UTF-8.
- Turn it on with `XPROF=1`; events (level 2) with `XPROF_SPANS=1`. xprof's own launcher (`launch_game`, for
  agents) sets both. If your project prefixes its switches, read these names as well.
- **Never block the game on xprof.** Put lines on a bounded queue (a few hundred) drained by one sender
  thread, `try_send` into it, and drop what does not fit. Count the events you drop and report them with the
  next batch (`"lost"`); xprof shows that count so nobody trusts a run with holes.
- If the connection fails, stay off for the run.

## Level 1: frames

### `hello` (first line)

```json
{"hello": {
  "app": "myengine", "pid": 1234,
  "frame": "frame.ms", "parts": "split", "target_fps": 60,
  "stack": ["split.cpu", "split.gpu"],
  "plumbing": ["myengine::profiler"],
  "meta": {"Profile": "high", "Switches": "MYENGINE_TAA=0 MYENGINE_LOD=2"},
  "series": [
    {"key": "frame.ms", "label": "Frame time", "unit": "ms", "hint": "", "better": "lower"},
    {"key": "split.cpu", "label": "CPU: recording", "unit": "ms", "hint": "fewer draws, more threads", "better": "lower"},
    {"key": "split.gpu", "label": "GPU", "unit": "ms", "hint": "lower resolution or effects", "better": "lower"},
    {"key": "draws", "label": "Draws", "unit": "", "hint": "", "better": "lower"}
  ]}}
```

| Field | Meaning |
|---|---|
| `pid` | your process: xprof reads its memory, thread names, symbols and Windows' counters, and screenshots its window |
| `frame` | the key of the frame-time series |
| `parts` | the prefix of the series that make up a frame (`split.` here): the frame chart's bar segments |
| `stack` | the parts that run one after another (stacked); the other parts run beside them |
| `plumbing` | code prefixes of your own recorder and hooks: a sample landing there counts for its caller |
| `meta` | shown in the top bar; `Switches` (space-separated `VAR=value`) is what Compare diffs between two runs |
| `series` | every number you send per frame, in order |

Series keys xprof treats specially, if you have them: `vram.used`, `vram.budget` (MB, drawn with memory),
`pools.*` (MB, your own memory pools on the memory chart), `storage.requests`, `storage.read` (MB),
`storage.busy` (ms), `storage.unpacked` (MB), `storage.unpacked busy` (ms) for streaming (the Runtime window).

### `f` (at every present)

```json
{"f": [frame_number, seconds_since_start, present_time_us, value_of_series_0, value_of_series_1, ...]}
```

`present_time_us` is on the **event clock** (below): it is how xprof finds which events belong to which
frame. Values are per frame (not running totals); send `null` for a value you do not have this frame.

Hook: right after your `Present` call returns, on the thread that presents.

## Level 2: events

Batches of events, as many as you like a line (thousands is fine):

```json
{"e": [[kind, thread_id, t0_us, duration_us, name, a, b, stack_or_null], ...], "lost": 0}
```

- `t0_us`: microseconds on one monotonic clock for the whole process (`QueryPerformanceCounter` converted),
  the same clock as `present_time_us`.
- `thread_id`: the OS thread id (xprof reads thread names itself; name your threads with
  `SetThreadDescription`, and pools as `name-<n>`, as `worker-3`: xprof treats them as one pool).
- `stack`: return addresses, innermost first, or `null`. Up to ~16 frames is plenty.

| kind | Send it for | `a`, `b` |
|---|---|---|
| `Span` | a step of your work on a thread (nested spans nest by time) | free |
| `Calls` | time inside the calls an application makes into you (translation layers) | free |
| `Wait` | a thread blocked: a lock, a condition, an event, a fence | `a` = address of the object waited on (a static gets named from your symbols); `b` = the fence value if it waits for the GPU, else 0 |
| `Wake` | a thread released something another may wait on: unlock, notify, set event, fence signal | `a` = the same object address as the waits it ends |
| `Poll` | a thread spinning on a value | free |
| `Kernel` | time in an OS call worth naming | free |
| `Frame` | a zero-length mark at each present, on the presenting thread | free |
| `Sample` | a sample of where a thread is (below) | `a` = the instruction pointer |

`Wait` and `Wake` with the same `a` are what lets xprof follow a frame's **critical path** from one thread to
the thread that released it. Without them every frame looks like its threads ran on their own.

**Samples.** One sampler thread at a high priority (`THREAD_PRIORITY_TIME_CRITICAL`, or it starves exactly
when frames are slow), around 1-4 kHz: for each thread worth sampling (yours, and the busiest of the
application's), `SuspendThread`, `GetThreadContext` (the instruction pointer, and a short stack walk from the
frame pointer or `RtlVirtualUnwind`), `ResumeThread`. Send each as a zero-length `Sample`. xprof names the
addresses from your PDBs (put them next to the binaries) and the modules' unwind tables, with source lines.

Record events into a ring buffer with plain stores and drain it on another thread every few milliseconds; the
recording must cost almost nothing, or it moves the numbers it measures.

## Level 3: extras

Each is optional; xprof shows what it gets.

| Line | What |
|---|---|
| `{"shader": {"hash": "…", "stage": "pixel", "state": "translated", "error": null, "bytes": 1234}}` | each shader as it is compiled or translated; `state`: `translated`, `failed` (draws using it are dropped), `not yet` |
| `{"dropped": {"reason": count, …}, "q": present_time_us}` | draws and dispatches you skipped since the last line, by reason (name the shader hash in the reason) |
| `{"stubs": {"function": calls, …}}` | functions the application called that you do not implement, and how often |

Commands come back on the same socket, one a line. Answer the ones you support, ignore the rest:

| Command | Answer |
|---|---|
| `shaders` | every shader's `shader` line again |
| `disasm <hash>` | `{"disasm": {"hash": "…", "text": "…"}}`: the shader's original code as text (any assembly or source) |
| `skip <hash> on\|off` | stop or resume issuing draws with that shader; answer `{"skipped": [hashes off now], "works": true}` |
| `waves` | for each shader whose original wave size differs from the GPU's: `{"wave": {"hash", "route", "how", "rewrites": [], "approximate": bool, "error": null}}`, then `{"waves_done": n}` |
| `capture` | the next whole frame as `{"capture": {"frame": n, "ops": [...]}}` (below) |
| `capture_pixel <u> <v> <aspect>` | as `capture`, plus the history of one pixel: `{"pixels": {...}}` (below) |

### Frame capture

`ops` are the frame's operations in the order you recorded them. A draw or dispatch:

```json
{"list": "0x1a2b", "draw": {"kind": "draw 3x1", "pipeline": "name", "state": "free text",
  "targets": [{"id": "0x…", "w": 1920, "h": 1080, "format": 10}], "depth": null,
  "viewport": [0, 0, 1920, 1080], "shaders": ["hash", "hash"],
  "reads": [{"shader": "hash", "slot": "t3", "what": "free text",
             "texture": {"id": "0x…", "w": 1024, "h": 1024, "format": 98},
             "stand_in": null}]}}
```

Anything else (copies, barriers, waits, a dropped draw as `"DROPPED <reason>"`): `{"list": "0x…", "text": "…"}`.

`format` is the DXGI format number. `stand_in` is the heart of it: when a view a shader reads is **not** the
real texture, say what it is instead. xprof groups those into findings, by these words:

- starts with `grey`: a placeholder colour while the texture is not loaded (`grey 1x1 stand-in: …`);
- contains `upload`: a null view while the texture uploads (`null view (reads 0: black) until its upload has run`);
- contains `could not make`: a null view because the view could not be created (unsupported format or size).

Hook: where you record each draw/dispatch into the command list, after binding. Only while a capture is
asked for; it costs nothing otherwise.

### Pixel history

With `capture_pixel u v aspect` (`u`, `v`: 0..1 across and down the screen; `aspect`: its width over height),
right **after** each draw or dispatch of the captured frame, copy the pixel at (u, v) of each texture it
wrote that has the screen's shape (within a few percent; 2D, one sample, not depth) into a read-back buffer:
`CopyTextureRegion` of a 1x1 box, the texture moved to `COPY_SOURCE` and back to its state before. When the
GPU has finished those command lists:

```json
{"pixels": {"frame": n, "u": 0.45, "v": 0.7, "full": false, "values": [
  {"op": 17, "texture": "0x…", "w": 1280, "h": 720, "x": 576, "y": 504, "format": 10,
   "bytes": "32 hex digits: the pixel's first 16 bytes"}]}}
```

`op` is the index into the capture's `ops`. xprof decodes the usual render-target formats and shows where the
pixel changed and where it went black.

## Checklist

1. A sender thread and a bounded queue; `hello` on connect; `XPROF=1` turns it on.
2. One `f` line per present, with your counters as series.
3. Spans around your CPU steps; `Wait`/`Wake` with object addresses around every blocking point; a `Frame`
   mark at present.
4. A sampler thread; PDBs next to the binaries.
5. Shader states and dropped draws; then the commands you can answer.
6. Frame capture records at your draw recording; stand-ins named as above.
7. Run xprof, start the game with `XPROF=1 XPROF_SPANS=1`, click a slow frame.
