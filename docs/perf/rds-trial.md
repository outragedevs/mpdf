# Scrolling over Remote Desktop: the CPU painter trial

What scrolling the same long PDF costs when mPDF draws its window on the processor with its own
painter (`apps/pdfcraft/src/soft/`, GDI through `softbuffer`) instead of wgpu on WARP. Measured
the same way as the step-0 baseline ([rds-baseline.md](rds-baseline.md)), on the same test
machine, so the two compare directly. Like the baseline, the numbers show a direction on one test
machine; they are not acceptance numbers for the firm's servers.

Measured on 2026-12-04.

## Setup

Everything not listed here is as in the baseline: the server, the user without administrator
rights, the 1920×1080 session, the loopback `mstsc` client with the default graphics policy
(protocol 0xA0600, AVC available but not in use), the 200-page synthetic document, the input (20
wheel notches a second for 20 s after 5 s of warm-up, then 10 s idle) and the start arguments
`--zoom 100 --layout continuous --page 1`.

| | |
|---|---|
| Trial build | `7e8b0432b-trial`: the trial branch rebased onto `feat/rds-bench` at `7c483f746`, egui at `e564680e` (the egui revision the baseline built with; the CPU path does not use egui-wgpu, only the fallback does). Painter by default, reduced effects on, at most 30 frames a second, frames at least 33 ms apart in a Remote Desktop session, no slower rate while scrolling |
| Harness | the measuring agent of the baseline (`1df9fb82c`); later harness commits on `feat/rds-bench` were not used, so both measurements ran the same driver |
| Series | one warm-up run after the agent started (discarded), then three runs of the trial 30 s apart. Two more trial runs followed, and one run of the step-0 build to check that the machine still measured as before (517 % of a core, 4.7 frames a second, 4 ms: as in the baseline) |
| Checks | every run's `mpdf.log` shows new page pictures throughout the scroll phase; none was dropped |

## Results

The trial row is the median of the three runs; the other rows are the baseline's.

| App | Setting | Scroll CPU (% of a core) | Output FPS | Encoding ms | p95 pass ms | dwm CPU (% of a core) | GDI first → last | Spread (CPU / FPS / encoding) |
|---|---|---|---|---|---|---|---|---|
| **mPDF trial** | CPU painter (default) | **18.3** (runs: 18.4, 18.3, 16.8) | **25.4** (25.4, 25.4, 24.9) | 4 (4, 4, 3) | 1.45 (painter 2.05) | 0 (runs: 12.3, 0, 0) | 19 → 19 | 8.7 % / 1.7 % / 25 % |
| mPDF step 0 | default (wgpu on WARP) | 507 | 4.8 | 4 | 1.3 | 0 | 22 → 22 | 0.9 % / 0.8 % / 0 % |
| mPDF step 0 | `PDFCRAFT_SCROLL_FPS=0` | 508 | 4.7 | 4 | 1.3 | 0 | 22 → 22 | 2.3 % / 3.1 % / 0 % |
| Acrobat | 26.003.22110 | 6.2 | 20.5 | 2 | — | 0 | 313 → 333 | 75 % / 1.0 % / 0 % |
| Power PDF | — | not measurable on the VM (installer refuses Windows Server); the owner compares on the real Remote Desktop server | | | | | | |

Input delay p95 is not measured, as in the baseline (administrator-only counter).

**Gate (median scroll CPU ≤ 100 % of a core, median output ≥ 25 frames a second): passed**, with
18.3 % and 25.4 frames a second.

- The CPU passes by a wide margin: about a 28th of step 0. The whole server was 11–13 % busy
  while the trial scrolled (median of the one-second samples), against 65–68 % at step 0; that
  includes the `mstsc` client, dwm and the Remote Desktop encoder.
- The frame rate passes narrowly. The painter presents 30 frames a second while scrolling (150
  frames per five-second summary, none unchanged), and the server encodes about 25 of them
  (RemoteFX input and output frames agree, no frames skipped). One of the three runs measured
  24.9; the two extra runs measured 25.6 and 25.3.
- `compare` says `repeatable: no`. The frame rate repeats (1.7 %); the CPU repeats to 8.7 % over
  the three runs but not over all five (15.2 to 18.4 %, 19 %); the encoding time is 3 or 4 ms,
  which the counter reports in whole milliseconds. At 16–18 % of a core a run's CPU is about ten
  of Windows' 1.6 % steps a second, so one step either way is about 9 %: the same limit the
  baseline met with Acrobat's few percent. The direction is not in doubt.
- **p95 pass time** is mPDF's own figure from `mpdf.log` (summaries inside the scroll phase,
  median): 1.45 ms for the interface pass (`begin_pass` to the end of `App::ui`) and 2.05 ms for
  the painter (tessellating, rasterising the changed part and presenting). Both together stay far
  below 15 ms, so nothing here asks the next design step to skip the interface pass while
  scrolling.
- mPDF now takes every wheel notch as its own step: 100 wheel steps per five seconds, all 20 a
  second, against about 5 a second at step 0. A run therefore covers more than five times the pages
  in the same 20 s (about 53 new page pictures per five seconds against 9–10, 5–6 ms each, on the
  three page render threads).
- Idle after scrolling: 0 % in every run, as at step 0.

## Idle, minimised and disconnected

Measured with one trial window open and the document at page 1, from the process's own CPU time
over 30 to 60 s (the `< 1 %` idle gate):

| State | mPDF CPU (% of a core) |
|---|---|
| Idle, window visible | 0.1 |
| Minimised | 0.1 |
| Remote Desktop client disconnected (60 s) | 0.0 |
| After reconnecting (30 s) | 0.05 |

The step-0 build measured 0.08 % while disconnected. All pass the gate.

## Correctness

- **Painter against wgpu.** The interface's own screenshot (`ui screenshot`) of the trial against
  one of the step-0 build, same document and position: 16,323 of 1,937,280 pixels differ (0.8 %),
  by at most 89 of 255 in a channel. These are the edges of text and icons, where the two
  painters antialias differently. The trial switched to wgpu (`PDFCRAFT_RENDERER=wgpu`) gives a
  picture identical to step 0's.
- **Restore.** A screen capture of the session before minimising the trial and after restoring
  it differ in 43 pixels (at most 213 of 255 in a channel); the window came back fully drawn.
- **Reconnect.** After the client disconnected and connected again, the window was drawn
  completely, with nothing black or stale: the painter redrew the whole window (1.9 Mpx) in the
  first frame after the reconnect. Windows had, however, taken the window out of its maximised
  state (it came back 9 px in from the edges, at a slightly smaller size), so a pixel comparison
  with the capture from before the disconnect differs in most of the window. The step-0 build
  does exactly the same on reconnect (its capture after reconnecting differs from the trial's in
  13,552 pixels, about as many as the antialiasing difference above), so this is how Windows or the windowing
  library treats a maximised window when the session's display comes back, not the painter.

## Start, switches and fallback

- Started by hand once and through a screenshot job: `ui state` reports `"renderer": "software"`
  and reduced effects active with `max_fps: 30`. The diagnostics log says
  `renderer: software (CPU painter, GDI through softbuffer)` and
  `reduced effects: on (software renderer), max 30 fps, dithering off`, followed by
  `software painter: … frames` summaries. (The effects line still ends in `partial repaint
  requested`, a wgpu term that means nothing on the CPU path.)
- `PDFCRAFT_RENDERER=wgpu` starts on wgpu (WARP) again, with the wgpu lines in the log and
  `"renderer": "wgpu"`.
- `PDFCRAFT_SOFTWARE_PROBE_FAIL=1`: the window opens drawn by wgpu, without a crash, and the app
  log has `the CPU painter didn't start: PDFCRAFT_SOFTWARE_PROBE_FAIL=1 made the probe fail;
  drawing with wgpu`. That line is in the app log (`logs/mpdf.log` in the data folder), not in the
  diagnostics log on the Desktop that the harness copies, and the diagnostics header lists the
  variable under neither machine nor switches.
- With wgpu kept from starting too (`WGPU_BACKEND=vulkan` on a machine without Vulkan, together
  with the probe failure), mPDF exits with code 1 and three error lines: the painter's, eframe's
  `Failed to create surface for any enabled backend`, and `wgpu didn't start either, after the CPU
  painter didn't start (…); its error is above`.

## What the server sends while scrolling

Captured with FreeRDP 3.15 as the client (`/gfx:AVC444`, protocol 0xA0701,
`/log-level:TRACE`), during one scroll run of each build; counted inside the 20 s scroll phase.

| Build | Frames sent (RemoteFX) | SurfaceToSurface | New bitmaps (WireToSurface1 / 2) | New bitmap pixels | Cache to surface | Solid fills |
|---|---|---|---|---|---|---|
| trial | 25.9 a second, ≈ 520 | 897 | 8,791 ClearCodec + 10 uncompressed / 144 progressive | 74 Mpx (3.7 Mpx a second, ≈ 0.14 Mpx a frame) | 29,480 | 880 |
| step 0 | 4.8 a second, ≈ 96 | 183 | 1,448 ClearCodec + 2 uncompressed / 32 progressive | 14 Mpx (0.7 Mpx a second, ≈ 0.15 Mpx a frame) | 5,591 | 145 |

**Scrolling arrives as a copy within the surface, not as whole new pictures**, with both
renderers: each frame carries one or two `SurfaceToSurface` copies, about 57 tiles from the
client's cache, and new ClearCodec tiles for about 0.14 Mpx, roughly the strip that scrolled into
view (7 % of the 1.94 Mpx window). The server finds the moved pixels itself; the painter's one
rectangle per frame does not keep it from doing so. Per frame the two builds send the same; the
trial sends five times as many frames.

The FreeRDP that Debian ships does not write the `Recv…Pdu` lines `rds-bench gfx-log` looked for
(only a build with rdpgfx debugging does); its gdi layer names each message instead
(`gdi_SurfaceToSurface`, `gdi_SurfaceCommand` with the codec, `gdi_CacheToSurface`,
`gdi_SolidFill`). `gfx-log` now counts those lines too (commit "Count FreeRDP's gdi lines in
gfx-log", also proposed for `feat/rds-bench`). SurfaceToCache leaves no line in such a build, so
the cache column is cache hits only.

## Runs left out

- The warm-up run after the agent started, by rule.
- A first FreeRDP capture of the trial: the loopback `mstsc` reconnected to the session and took
  it back from FreeRDP before the run, so FreeRDP saw no frames. It was repeated.
- Two attempts at the minimise test whose helper did not reach the window (it restored nothing,
  or a second and third mPDF instance were open); repeated with a single instance.

Raw runs stay in the gitignored `plan/rds-runs/`.
