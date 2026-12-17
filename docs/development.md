# Developing PdfCraft

Working instructions for agents and contributors are in `AGENTS.md` and `CLAUDE.md`. This page
collects what the desktop app reads from its environment and where it writes its diagnostics.

## Low-disk Cargo profile

When local build storage is constrained, select the opt-in `low-disk` profile explicitly:

```sh
cargo build --profile low-disk -p pdfcraft-cli
cargo test --profile low-disk -p pdfcraft-cos --lib
```

The profile inherits the normal development settings, including debug assertions, overflow
checks and line-table-only debug information, and disables incremental compilation for this
profile only. Ordinary `cargo build` and `cargo test` keep incremental compilation.

The development profile itself keeps only line tables for workspace code and no debug information
for dependencies. Backtraces show file and line numbers but no local variables or parameters; for
full debug information in workspace code (for a debugger), build with
`CARGO_PROFILE_DEV_DEBUG=true`.

Cargo stores custom-profile artifacts separately under `target/low-disk`. Switching between the
normal and low-disk profiles can therefore leave both sets of artifacts on disk. To remove only
the low-disk artifacts, run `cargo clean --profile low-disk`.

Building PdfCraft requires Rust 1.95 or later: the UI crate and its `egui` and `craft-ui`
dependencies need it, and the workspace `rust-version` states the same minimum.

## Annotation tool pin

The annotation quick bar's **Keep tool selected** pin is a shared preference, stored as the
boolean `comment_tool_pinned`. It survives application restarts, including when switched off.
Startup uses Select; the remembered pin applies when an annotation tool is picked. Older settings
without the key keep the default one-shot behavior. Non-boolean values are ignored, preserving
the current choice and the other valid settings.

The existing opt-in UI control channel uses the same preference:

```sh
pdfcraft-cli ui --control /path/to/control.json set key=comment-tool-pinned value=true
pdfcraft-cli ui --control /path/to/control.json state
pdfcraft-cli ui --control /path/to/control.json wheel x=700 y=400 dy=-3
```

`ui.state.comment_tool_pinned` reports the boolean. `ui.set` accepts `true` or `false` and refuses
other values before changing the preference. This changes interface settings only.

`ui.wheel` turns the mouse wheel over a point (`line`, `point` or `page` units, spread over 1 to 60
`steps`, one a frame, each setting the pointer over the point first, so a pointer moved between
steps does not take the rest of the turn elsewhere; under a frame cap, at most four seconds' worth of frames, the one that releases held modifiers included, so a call ends
within its 5 s; one cut off by the deadline, or because the document, dialog or focus changed after its first
step (the rest would scroll another document), says how many of its frames were applied; one batch goes into
each frame, never two into repeated passes of one frame; ⌘/Ctrl line notches zoom as far as the
real wheel's, and modifiers are set as a real keyboard sets them (`command` is ⌘ on macOS and
Ctrl elsewhere; `mac_cmd` outside macOS means Ctrl), so a notch never both zooms and scrolls; the reply comes once the request's own last frame of input is drawn); a negative
`dy` scrolls the document down.

## Interface appearance

Display theme saves System, Light or Dark separately from the palette currently drawn. New
installations still default to Light. System follows native appearance events on macOS and
Windows. The native window keeps its inherited appearance in every mode; both egui style branches
use the selected application palette, so desktop changes cannot override a manual choice.

System falls back to Light if no appearance is available. This does not rewrite the saved
System choice. Page and document colours retain their existing behavior.

## Logs

The desktop app writes its `log` records to standard error and to `logs/mpdf.log`: macOS
`~/Library/Application Support/mPDF/logs/`, Windows `%LOCALAPPDATA%\mPDF\logs\` (kept local so
logs never inflate roaming RDS profiles; settings stay in `%APPDATA%\mPDF\data\`). In portable
mode (a `portable.txt` or `mPDF.portable` file next to the executable, as the Windows portable zip
ships) the data folder is `mPDFData\` beside the executable, and logs, crash recovery and new
digital IDs go there too. A start from a desktop menu, Finder or the Start menu has no terminal,
so this file is what to attach to a bug report: a failed autosave, a page that would not render,
a render worker that could not start and the report of an internal error all land there.
Each launch moves the previous log to `mpdf.1.log` (and that one to `mpdf.2.log`), so the
log of a run that crashed survives the next start. The file stops growing at 16 MiB. `--version`
writes no file.

By default PdfCraft's own crates (`pdfcraft*`) log at `info` and everything else at `warn`.
`RUST_LOG` replaces that with env_logger-style directives, for example `RUST_LOG=debug`,
`RUST_LOG=warn,pdfcraft_render=trace` or `RUST_LOG=info,wgpu_core=warn`; a directive ending in `*`
covers every target starting with it (`pdfcraft*=debug`). The logger is
`apps/pdfcraft/src/logging.rs`. It never records the control-channel token or document passwords.

## GPU surface limits

The desktop renderer enables the selected adapter's supported 2D texture extent, while keeping
egui-wgpu's other device requirements. Restored windows on mixed-DPI monitors can exceed its
default 8192-pixel extent even when the GPU supports a larger surface (#577). The enabled extent
never exceeds the adapter's capability. A window larger than even that (restored at another
monitor's scale, or stretched across monitors) gets a surface fitted within the limit and is drawn
at a correspondingly lower scale instead of panicking in `Surface::configure` (vendored egui-wgpu,
`surface_fit`; see `vendor/README.md`). On DX12, PdfCraft's Windows default, the surface is
stretched over the window: softer, but complete and lined up with the pointer. wgpu's GL backend
copies it unscaled into a corner of the window instead.

For blurry or incorrectly scaled UI reports, attach `mpdf.log`. Look for the successful
startup `renderer:` line, which records the wgpu adapter, device type, backend and enabled texture
limit, or the OpenGL renderer. Also look for the `drawing it at … and scaling it up` warning: it
means PdfCraft hit the surface-size safety fallback and rendered below the physical window size, so
softness is expected.

## Renderer fallback

PdfCraft draws with wgpu, and starts again with eframe's own OpenGL renderer (glow) when wgpu fails
before the app is created: no adapter, no device, or a window surface the device can't configure.
The last of these was a panic, not an error, because wgpu's default error handler panics and
eframe configures the surface before any app code runs; a 2015 Intel GPU whose driver timed out in
`Surface::configure` on wgpu's GL backend closed PdfCraft at launch (#519). Vendored egui-wgpu
configures a new window's surface inside `winit::catch_errors` and returns a validation,
out-of-memory or internal error as `WgpuError::ConfigureSurface` (see `vendor/README.md`). Still a
panic, as upstream: an error in a later reconfigure (resizing, a lost surface); a device lost
during that first configure (wgpu reports it only to a callback, so the first frame panics, after
the app has started); and a window shown at zero size, which is first configured on resize. If
OpenGL can't start either, PdfCraft exits with both errors in the log. The fallback is logged at
`error`, with the wgpu error. Renderer resource creation now uses the same scopes and returns
`WgpuError::CreateRenderer` before the app is created, so a rejected `egui_pipeline` can also
reach this retry instead of the uncaptured-error panic handler. This does not fix the failing
driver's shader compilation, and explicit `PDFCRAFT_RENDERER=wgpu` still disables the retry.
`PDFCRAFT_RENDERER` skips it or chooses OpenGL from the start.

## Software renderers

Without a graphics processor (a virtual machine, a Remote Desktop or Citrix session), wgpu draws on
the CPU: WARP ("Microsoft Basic Render Driver") on Windows, llvmpipe or lavapipe elsewhere, and the
log says `(Cpu, …)` after the adapter's name (#1582, #4739). Every frame then fills its pixels in
software. Measured on lavapipe with a 1440×920 window, a frame costs about 100 ms of CPU against
2 ms on a GPU, nearly all of it pixel fill, so the cost follows the area drawn: page drop shadows
alone were a fifth of it.

While wgpu's adapter is a CPU, PdfCraft reduces effects (`crates/ui-egui/src/platform/effects.rs`):

- no page drop shadows and no edge fades in the page view and Organize Pages. Preferences ▸ Show
  page edge shadows keeps its saved value, which applies again with a GPU;
- no paper under a page whose raster has loaded (it is opaque and covers the page). The paper stays
  while a page renders, under tiles, and while an image is dragged;
- no shadows under dialogs, menus, the floating hotbar, the find bar or the snapshot bar, and no
  hover lift on Home cards;
- no blinking text cursor, which redraws the window each blink;
- no animations while Preferences ▸ Animation effects follows the system setting: a wheel notch
  scrolls in the frame it arrives, as with the system's own setting off. An explicit On stays on;
- at most 30 frames a second (`PDFCRAFT_MAX_FPS`, `0` for no cap). egui draws a frame for every
  pointer move, and over Remote Desktop moves arrive faster than WARP draws, so cheaper frames
  alone only meant more of them. Input that arrives meanwhile waits for the next frame, at most
  one interval; a resize is drawn at once;
- repaint only what changed (egui's partial repaint, `egui_wgpu::PartialRepaint`): the window
  keeps its last frame, a frame that looks the same as the one before is neither drawn nor
  presented, and one that changed in a few places (a hover highlight, a caret) is drawn only
  there;
- no dithering from the next start on. egui fixes it when the renderer is created, before the
  adapter is known, so the app saves which adapter the last start drew on
  (`last_start_software_renderer` in `app.ron`) and reads it before the window opens.
- textures filtered without a sampler (`egui_wgpu::filters_textures_by_hand`): on a CPU adapter
  egui's pipeline reads texels and blends them itself, so the rasterizer emulates no sampler.
  It draws what the sampler draws, within one level per channel; storytold/craft-anything#1926
  measured the sampler's cost on WARP.

`PDFCRAFT_REDUCED_EFFECTS=1` reduces effects on any adapter, `0` never does, and either one also
decides dithering for that start. The log says which applies: `reduced effects: on (software
renderer), max 30 fps, dithering off`. On the control channel, `ui.set reduced_effects auto|on|off`
(or `--reduced_effects`) overrides it for the session, and `ui.state.reduced_effects` reports
`{mode, active, software_renderer, max_fps}`. OpenGL (glow) reports no adapter, so there only the overrides
apply.

### CPU painter

On Windows, mPDF can draw its window without wgpu, on the processor (`apps/pdfcraft/src/soft`):
it rasterizes egui's shapes itself, redraws only the tiles that changed, and presents them through
GDI (vendored softbuffer, `vendor/README.md`). Over Remote Desktop this sends only what changed,
where WARP redraws and presents whole frames.

It is chosen at start-up:

- unset `PDFCRAFT_RENDERER`: in a remote session (`SM_REMOTESESSION`, or a session other than
  the one on the machine's own screen, `GlassSessionId`) on a machine whose graphics adapters
  (DXGI) are all software or Microsoft's own (Basic Render Driver, WARP, Remote Display adapter).
  A machine that doesn't answer one of these questions keeps wgpu;
- `PDFCRAFT_RENDERER=software` (or `soft`, `cpu`): always, local sessions included;
- `PDFCRAFT_RENDERER=wgpu` or `gl`: never.

If the painter can't start on the window, the same start draws with wgpu (not OpenGL); if wgpu
fails too, mPDF exits with both errors in the log. If a present fails once the window is shown,
the painter's presenter is made anew and the frame is tried again, sooner, then later. Windows
refuses a copy for a moment as the session locks, disconnects or shows its secure desktop, and
that is ridden out: only when presents have kept failing for at least 3 seconds, with nothing
presented in between, does mPDF keep the unsaved changes for recovery, close the window and start
again on wgpu (`PDFCRAFT_RENDERER=wgpu`, so it never restarts a second time), with the reason in
the log (`restarting on wgpu: …`). The unsaved documents wait in the recovery folder, and the
paths of the saved ones are written there too, best effort. The new start opens those paths as it
opens any file (one that is gone gives the usual message) and offers the unsaved changes through
its usual recovery question; it doesn't reopen the last session on top of them. Not kept across
the restart, as on a normal quit: documents with no unsaved change that are in no file (a compare
report, an attachment in its own tab), files still opening or waiting for their password, the
Combine files list and the images waiting in "Create PDF from images". Files another launch hands
over while the window is getting ready to restart are not opened either, and each is named in the
log. A launch the closing window turns away opens a window of its own, which may offer the same
unsaved changes too, as two windows started after a crash both do. If the new start can't be
launched, mPDF ends with that error in the log and the next start offers the changes. If an unsaved change can't
be kept, mPDF doesn't restart: the window and its documents stay, and the painter keeps trying.

Effects are reduced as on a software rasterizer, without the notice about a slow adapter, and
`last_start_software_renderer` is not written, so a later start on a graphics processor doesn't
begin reduced. Frames stay at 30 a second at most (`PDFCRAFT_MAX_FPS`), and a scrolled frame
presents only what changed. The painter doesn't dither.

The diagnostics log says what the machine answered (`remote session: yes|no`, `glass session:
remote|local|unknown`, `hardware adapter: yes|no|unknown`) and why the painter draws
(`renderer: software (CPU painter, remote session without a graphics adapter)` or
`(CPU painter, PDFCRAFT_RENDERER=software)`, naming the value as it was set, `soft` or `cpu`
too). The effects line says `own damage tracking` there instead of `partial repaint`. On the
control channel, `ui.state.renderer` is `wgpu`, `gl` or `software`.

`PDFCRAFT_SOFTWARE_FAULT` makes the painter fail on purpose, to try the fallback and the
recovery: `probe` (it never starts, so wgpu draws), `present` (one present fails, and a new
presenter rides it out), `present-twice` (the first present fails and so does every one after it,
so after 3 seconds mPDF restarts on wgpu) or `panic`. A fault other than `probe` can wait, `<fault>@<seconds>` (for example `present-twice@20`), to leave
time to open and edit documents first. Only for testing.

## Measuring over Remote Desktop

`apps/rds-bench` measures mPDF and other PDF readers on a Windows server in a Remote Desktop
session: the same wheel input to each app, the server's performance counters, and the app's GDI
objects. It opens no network connection; jobs and results are files.

**Running inside the session.** Input sent with `SendInput` reaches only an interactive desktop,
so nothing measured runs over ssh. A local user (here `bench`) runs `rds-bench agent` in its own
Remote Desktop session. Set up once, as an administrator:

- create the user and add it to *Remote Desktop Users*;
- put a shortcut to `rds-bench.exe agent --queue C:\bench\queue --runs C:\bench\runs` in the
  user's Startup folder, and give the user write access to both folders;
- let nobody else write to the queue folder: a job names a program, and the agent starts it as
  the measuring user. For example
  `icacls C:\bench\queue /inheritance:r /grant:r "Administrators:(OI)(CI)F" "SYSTEM:(OI)(CI)F" "bench:(OI)(CI)M"`;
- log the user off and on again.

Input delay is not measured: Windows lets only administrators read the *User Input Delay*
counters, a plain user, even in *Performance Monitor Users*, gets "No valid counters", and the
summary then lists them under `missing`.

**The client.** Connect to the session as that user with `mstsc` (on the server, to `127.0.0.2`,
from an administrator's console session), or with FreeRDP from another machine
(`xfreerdp3 /size:1920x1080 /gfx:AVC444`). Each job records which one with `--client`. Disconnecting
leaves the session running but without a client, so measure only while connected.

**A job.** `rds-bench enqueue --queue C:\bench\queue --app NAME --exe PATH --pdf PATH --client
NAME [--arg A]... [--env K=V]... [--id ID] [--kind scroll|screenshot|soak]
[--control-cli PATH] [--close polite|force] [--title TEXT] [--modifiers ctrl] [--affinity N]
[--cycles N --cycle-minutes M]` writes `<id>.json` into the queue, and refuses an id
that is already queued or taken by the agent. The agent refuses a job file not named `<id>.json`. `--arg` goes before
the PDF path. The agent looks at the queue every 2 s, moves the job to `queue/running/` and, when
it ends, to `queue/done/`. A job file that does not read, or whose id already has a run folder,
is refused with a note beside it in `queue/done/`.

A job whose program already runs in the session is refused: the new start could hand the
document to that instance, outside the run's job. Apps that reopen a document where it was
left need an argument that sets the start (mPDF: `--page 1`), or each run starts further on.

**The app is a job object.** The agent starts the program through `rds-bench launch`, which it
puts into a new Windows job object before telling it to go, so the program and every process it
starts, and they in turn, are in the run's job from their first instruction, also after the
process that started them has ended. The window search, the CPU, GDI and USER readings and
closing work on the job's processes and on no others: a process outside the job (the same app in
another session, a helper a service started, an unrelated process given a reused pid) is never
measured or closed.

A scroll job starts the app, finds the largest visible window of a process in the job whose
title names the PDF within 30 s (mPDF and Acrobat title
their window with the open document, so a start screen is passed over; `--title` gives the text
for a PDF that shows its document title instead of its file name), maximizes it, moves the
cursor to its centre, clicks there (Windows refuses `SetForegroundWindow` to the agent, and
mPDF's page view scrolls with the wheel only while its window has the focus; a run whose app did
not take the focus stops) and, after the warm-up (5 s from launch), sends 20 wheel notches a
second for 20 s, then records 10 s of idle. Before every notch it checks that the cursor is still at
that point (on another panel of the same window the notches would scroll the panel), that the
measured window is the top-level window under the cursor and has the focus, and that no modal dialog of the app
disables it: a first-run dialog or prompt, or one that opens mid-run, stops the run instead of
being measured, with the reason in `error.txt`. So does the window or its process going away
during the idle phase, and a notch sent more than 250 ms after its
planned time or after the scroll phase ended (a server too busy for the agent to keep the steady stream). typeperf starts after the app's window is up: it expands `\Process(*)`
only when it starts. At the end each process in the job is asked to close (`taskkill` without `/f`). If the job
still has processes after 10 s one may be asking to save: they are left open and the run fails,
unless the job says `--close force`, which only throwaway documents should; then the job's
processes, and only they, are ended. rds-bench reads Windows' English
counter names, so it measures only on an English Windows installation; a run elsewhere fails
with that reason.

`--modifiers ctrl` holds Ctrl down around each notch, in the same `SendInput` call, so the run
zooms instead of scrolling, fifteen notches in and then fifteen out, again and again, so the zoom never
stops at mPDF's smallest or largest (a plan whose notches make whole turns is refused: it would
end at the zoom it started at); no other key is accepted, and only a scroll job holds one. `--affinity N` limits the run's job object
to the first N logical processors (1 to 64), from before the app starts, for one-processor runs;
a machine with fewer processors refuses it. Both are part of the fingerprint, so such runs do not
compare with plain ones.

A scroll job with `--control-cli mpdf-cli.exe` (mPDF only) starts mPDF with `--control`, as a
screenshot job does, and saves `ui state` after the focusing click (`state-before.json`) and
after the idle phase (`state-after.json`). A dialog or prompt inside mPDF's window (a link's
confirmation opened by the click, a script's question), which the window checks cannot see,
makes the run invalid (`modal: <title>`, from `ui state`'s `modal`), and so does a run whose
active page and zoom did not change (`no progress: …`). The open control channel is part of the
fingerprint, so such runs compare only with runs that had it too.

A screenshot job (`--kind screenshot --control-cli mpdf-cli.exe`, mPDF only) starts mPDF with
`--control` (its control file, which holds the token, in a folder of its own under the agent's
temporary folder, removed after the run, never in the run folder), waits the warm-up and until `ui state` shows the job's PDF open and active (30 s at
most), and saves that state and `ui screenshot`; each call gets 60 s.

A soak job (`--kind soak --control-cli mpdf-cli.exe --cycles N --cycle-minutes M`, mPDF only, at
least 2 cycles and at most 24 hours in all) keeps mPDF open for hours while the session is
disconnected and reconnected from outside (a FreeRDP loop on another machine). Cycle n is planned
n − 1 cycle lengths after the first, on the agent's own clock. A cycle starts scrolling only once
`SendInput` gets through (it fails while the session is disconnected or locked), and
`cycles.csv` records how late that was. Each cycle sends 300 wheel notches at 20 a second (a
disconnect part way is waited out and the rest sent after clicking into the window again; before
every notch the cursor, window and focus are checked as in a scroll run, and the window is
clicked into again when they fail), then
`ui key key=Home`, waits 5 s, saves `ui state` and `ui screenshot` (mPDF's own buffer) and copies
the window's client area from the session's screen with PowerShell's
`Graphics.CopyFromScreen` (winsafe reads pixels back only through an `unsafe` call). A capture
that fails or takes over 30 s leaves no picture and is noted in `cycles.csv`, and so does a
capture whose size is not that of mPDF's buffer. The agent declares itself DPI aware, so window
rectangles and the capture agree in pixels at any display scaling. `ui state` before the first
notch and after the last shows whether the view moved. A cycle is `complete` in `cycles.csv`
when it sent every notch, the view moved, `Home` brought page 1 back and the screen was
captured, all before the cycle's end (a window no longer maximised after a reconnect is maximised
again first); `reconnected` says whether the cycle's pictures, all taken in one connection,
followed a disconnect: input refused while `qwinsta` lists the session as `Disc` (a locked
desktop refuses input but stays `Active`, and a `qwinsta` that fails proves nothing). While the
session is disconnected the agent checks once a second that mPDF's window and process are still
there. The screen is captured as 24-bit RGB, so its alpha cannot differ from the buffer's. A dialog in mPDF,
or the app's window or process going away, ends the soak with `error.txt`. Every minute a row of
`soak.csv` sums GDI and USER objects, handles and private bytes over the job's processes (blank
when one could not be read); a row that cannot be written ends the soak at once.

Every external tool the agent runs (`cmd`, `wevtutil`, `reg`, `qwinsta`, `tasklist`, `taskkill`,
`typeperf`, the capture) is ended after 30 s, and a run whose tool timed out fails with that in
`error.txt` instead of holding the agent.

**The run folder** `runs/<id>/`:

| File | What |
|---|---|
| `job.json` | the job as run |
| `run.json` | the run's id (job id, start time, agent pid) and its setup fingerprint: absolute program path and SHA-256 (the program hashed is the one started), the machine (the first 16 hex digits of a SHA-256 of its Windows `MachineGuid`; a run that cannot read it is refused), arguments, environment (the job's variables over the inherited `PDFCRAFT_*`, `WGPU_*` and `WEBVIEW2_*` ones), the PDF's absolute path (mPDF reopens a document where it was left, by path) and SHA-256, plan, client label, Windows build, window station and screen size, and, when set, the held keys, the processor limit and whether mPDF ran with its control channel open; not the negotiated graphics mode, which Windows logs for the whole server without naming the session (`tags.json` keeps those events); the program or PDF may be at most 4 GiB |
| `tags.json` | Windows build, client, the last RdpCoreTS graphics events (162, 170), session id and window station name (`rdp-tcp#1`, from `qwinsta` at the start of the run), the session's dwm process id, screen size |
| `counters.csv`, `counters.txt` | typeperf's samples, once a second, and the counter list it read |
| `job.csv` | the job, once a second: its CPU time so far (ended processes included), GDI and USER objects summed over its processes, and its pids; blank where a reading failed |
| `wheel.csv` | each notch's planned and actual send time |
| `phases.json` | start and end of the scroll and idle phases |
| `mpdf.log` | what mPDF wrote to its diagnostics log during the run, for mPDF jobs: from the Desktop, or where mPDF puts it when the Desktop cannot be written |
| `state.json`, `screen.png` | screenshot jobs |
| `state-before.json`, `state-after.json` | scroll jobs with `--control-cli` |
| `soak.csv`, `cycles.csv`, `scroll-<n>-before.json`, `scroll-<n>-after.json`, `state-<n>.json`, `cycle-<n>.png`, `screen-<n>.png` | soak jobs: resources every minute, each cycle's start, notches, whether the window was still maximised at its start and at the capture, whether the capture worked, whether a disconnect came before it and whether it was complete, its state around the notches and after `Home`, and its buffer and screen pictures |
| `error.txt` | why a run failed |

The folder is called `<id>.partial` while the run is under way and gets its name once the app is
closed and `error.txt`, if any, is written (if it cannot be written the folder keeps the
`.partial` name), and `summarize` refuses a `.partial` folder, so it never reads a run that may
still fail;
`compare` also checks for an `error.txt` written after the summary.

Times are the server's local time, as typeperf writes them.

**Reading the results.** Copy the run folders to a development machine, then
`rds-bench summarize RUN_DIR` writes and prints `summary.json` (CPU in percent of one core during
scrolling and idle, frames sent, kilobits sent a second, encoding time, dwm, input delay p95, GDI and handles (a
typeperf row counts for handles only when every process the job listed on both sides of it has a
value there, so a helper started after typeperf, which has no column, does not leave a partial sum); a counter
the run lacks is `null` and named in `missing`; a run with an `error.txt` is marked `invalid`,
also when it failed before it measured anything or its counters were cut off, and so is a run
in which the app's CPU, the frame rate or the encoding time is missing or has values for less
than 80 % of its phase). The app's CPU is the job's own accounting in `job.csv`, second by
second, from the intervals between two readings that lie wholly inside the phase (one that
starts in the warm-up or ends in the idle phase is neither's; they must cover 80 % of the phase
less one second); its handle counts and input delay are typeperf's rows of the job's pids, matched by each
sample's `ID Process` (Windows renumbers `name#N` instances) and only from 1.5 s before a pid's
first to 1.5 s after its last reading in `job.csv`; the client's CPU is that of the one `mstsc` process on the server while scrolling, for a client
label starting with `mstsc`, and unknown when there were more (or for a client elsewhere); the
RemoteFX counters are those of the
session's own instance: window station `RDP-Tcp#1` is instance `RDP-Tcp 1`. The summary carries
the run's id and fingerprint. `rds-bench compare RUN_DIR RUN_DIR...` says whether repeated runs
agree within 10 % (or, for scroll CPU and encoding time, within one step of their counter: one
15.625 ms tick of CPU time in a one-second reading plus 0.2 points for the readings' whole
milliseconds, one millisecond), and refuses invalid runs, a run given twice (by path or by run id), a run
without `run.json`, a `summary.json` that is not the summary of its folder's `run.json`, and runs
whose fingerprints differ, naming the fields.

`rds-bench soak-summary RUN_DIR [--warmup-minutes N]` (60 unless given) prints a soak's verdict:
the range of GDI and USER objects after the warm-up, the least-squares growth of handles and of
private memory per hour after it, the private peak after the warm-up over the peak during it,
whether every cycle's buffer and screen pictures are identical to the first cycle's and each
screen picture to its own cycle's buffer (`png-diff` max 0), and whether every cycle is
`complete` in `cycles.csv` (all its notches, page 1 after `Home`, a screen capture). `flat`
needs a row with every value in at least nine in ten of the minutes planned after the warm-up, GDI and USER ranges of at most 2, at most 10 handles and 2 MiB an hour, a peak at most
32 MiB over the warm-up's, every picture checked and identical (a missing picture, from a
failed capture or a cycle that was never connected, is unknown and fails it) and every cycle
complete, and at least one cycle after the first must have taken its pictures in a new connection
(a soak whose disconnect loop never ran checked no picture after a reconnect). It exits 1 unless the soak is flat, and also when the run has an `error.txt`.

**What the server sends.** Connected with FreeRDP at `/log-level:TRACE`, `rds-bench gfx-log
FILE` counts the graphics messages in the client's log: copies within the screen
(`SurfaceToSurface`, how a scroll can arrive without new pixels), new bitmaps (`WireToSurface1`,
and `WireToSurface2` for progressive tiles), solid fills and cache hits. It reads the `Recv…Pdu`
lines of a FreeRDP built with rdpgfx debugging and the `gdi_…` lines every FreeRDP 3 build writes
at that level; SurfaceToCache shows only in the former.

## Preferences

The PrintCraft-to-PdfCraft migration runs first. macOS, Windows and portable copies keep their
preferences in their usual locations.

## Environment variables

| Variable | Effect |
|---|---|
| `RUST_LOG` | Log levels for standard error and the log file (see [Logs](#logs)) |
| `RUST_BACKTRACE` | `1` adds a backtrace to the report of an internal error |
| `WGPU_POWER_PREF` | GPU choice; by default PdfCraft draws on the GPU that drives the primary display (Windows), else the low-power (integrated) GPU. The log says which one was chosen |
| `WGPU_BACKEND` | Graphics backend; by default Windows uses Direct3D 12, falling back to OpenGL |
| `WGPU_DX12_PRESENTATION_SYSTEM` | Windows, Direct3D 12: `hwnd` presents through a swap chain on the window itself, which Windows stretches while the window is resized (#2738); unset or `visual`, PdfCraft presents through a DirectComposition visual |
| `WGPU_VALIDATION_INDIRECT_CALL` | `1` turns wgpu's check of indirect draw arguments back on. PdfCraft draws nothing indirectly and turns it off, since the compute shader the check needs fails to compile on some drivers (Metal on an Intel Iris Pro), which lost the device at start-up |
| `PDFCRAFT_REDUCED_EFFECTS` | `1` reduces effects (no shadows, fades, paper under loaded pages, caret blink, system-following animations or dithering) on any adapter; `0` never does; unset, they are reduced while wgpu draws on a CPU (see [Software renderers](#software-renderers)) |
| `PDFCRAFT_MAX_FPS` | Frames a second while effects are reduced: `1` to `240`, `0` for no cap; unset or anything else, 30 (see [Software renderers](#software-renderers)) |
| `PDFCRAFT_RENDERER` | `gl` starts with OpenGL (glow) and never loads wgpu; `wgpu` reports a wgpu failure instead of retrying with OpenGL; `software` (Windows) draws with the CPU painter; unset, the CPU painter draws in a remote session without a graphics adapter, and otherwise wgpu is retried with OpenGL when it can't start (see [Renderer fallback](#renderer-fallback) and [CPU painter](#cpu-painter)) |
| `PDFCRAFT_ZOOM_STRETCH` | `1` makes the CPU painter stretch a zoomed page's old picture until the one at the new zoom arrives, as wgpu does; unset or anything else, the CPU painter shows the page's blank paper meanwhile, which is cheaper to draw and to send over Remote Desktop (see [CPU painter](#cpu-painter)) |
| `PDFCRAFT_SOFTWARE_FAULT` | Testing only: `probe`, `present`, `present-twice` or `panic` makes the CPU painter fail on purpose, optionally after a delay (`present@20`) (see [CPU painter](#cpu-painter)) |
| `PDFCRAFT_BUILD_LABEL` | Build time: a label for a local or patched build (letters, digits, inner dots), shown after the version in `--version`, About and the log (`0.7.1 (titlebar)`). |
| `CRAFT_FONTS_DIR` | Build time: a [craft-fonts](https://github.com/storytold/craft-fonts) checkout to embed (Japanese fonts) |
| `PDFCRAFT_TEMPLATES_DIR` | Build time: a private folder of office template pictures to embed (a cover sheet and stamp pictures; see [Template pictures](#template-pictures)) |

## Template pictures

- `PDFCRAFT_TEMPLATES_DIR=<folder> cargo build` makes `crates/templates/build.rs` embed an
  organisation's own template pictures for the cover sheet and stamp buttons. The folder holds
  `cover.png` (or `cover.jpg`) and a `stamps/` folder with one PNG or JPEG per stamp, named by its
  file name without the extension; both are optional, but one must be there, and every picture must
  decode whole (layout and checks:
  `crates/templates/src/embed.rs`). A folder that breaks the layout fails the build with a message.
- The folder is private material of whoever builds: it is never committed, never downloaded and
  not listed in `ATTRIBUTION.toml` (which covers what this repository ships to everyone). Without
  the variable, as in CI, nothing is embedded, the two buttons are hidden and everything builds and
  tests pass. Code that uses the pictures works when there are none.
- A stamp picture without transparency gets its near-white background made transparent when it is
  placed; for the best edges, prepare the files with transparent backgrounds and trimmed margins.

## Fonts and attribution

- `CRAFT_FONTS_DIR=<craft-fonts checkout> cargo build` makes `crates/fonts/build.rs` embed the
  craft-fonts faces as `pdfcraft_fonts::CRAFT_FONTS`. Without it PdfCraft builds, tests and runs, but
  has no Japanese face: Japanese UI text shows replacement boxes and writing Japanese into a PDF
  returns an error. Release builds set it (`.github/workflows/release.yml`), and `ATTRIBUTION.toml`
  lists it as a `[[build_input]]`. Code that uses `CRAFT_FONTS` works when it is empty.
- mPDF reads no font installed on the machine: the interface and the pages are drawn with embedded
  faces only (`why/removed-features.md`).
- `cargo xtask assets` fails when an asset file has no `ATTRIBUTION.toml` entry, an entry's hash is
  missing or wrong, a licence is not on the allowlist or its file is missing, or an image, icon or font
  names Adobe as author, except a font under OFL-1.1 alone. The Adobe non-visual data allowed is the
  closed list in `xtask/src/assets.rs` (`adobe_data = true`).
- The Merkel signet and the mPDF app icon (`assets/app-icon/`) are trademarks of Steuerkanzlei
  Merkel, not open source (terms in `docs/brand/LICENSE-brand.txt`). The ArtCraft name, wordmark
  and logos of upstream PdfCraft are not shipped by this repository.
