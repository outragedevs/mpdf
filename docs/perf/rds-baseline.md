# Scrolling over Remote Desktop: the step-0 baseline

What scrolling a long PDF costs on a Remote Desktop Session Host, measured before any change to
mPDF's renderer. Later steps compare against these numbers. They show a direction on one test
machine; they are not acceptance numbers for the firm's servers.

Measured on 2026-12-04 with `apps/rds-bench` at commit `1df9fb82c` of `feat/rds-bench` (how it
works: [development.md](../development.md), section on rds-bench).

The mPDF rows were measured with that commit. The harness then changed: the agent runs each app
in a Windows job object, takes the app's CPU from the job's own accounting, sums GDI objects over
the job's processes and writes each run's setup into `run.json`. mPDF is one process, so its
numbers mean the same under both, and a new series with the changed harness (commit `efb2dd5d2`)
agreed with them (mPDF default 493–515 %, 4.7–4.8 fps, 4 ms). Acrobat's processes had been picked
by name, so its row was measured again with the changed harness in that series.

## Setup

| | |
|---|---|
| Server | the test VM: Windows Server 2025 Standard, build 10.0.26100.1742, RDS Session Host, 8 cores (AMD Zen 5, AVX2 and AVX-512), 12 GiB, no GPU (Microsoft Basic Display Adapter). The 8 cores are the VM's; the host is shared with other VMs, so the numbers are a direction, not acceptance |
| Session | a local user without administrator rights, 1920×1080, 32-bit colour |
| Client | `mstsc` on the same server, connected to `127.0.0.2` (loopback), full screen; the firm uses `mstsc`. Graphics protocol 0xA0600, mode 0, H.264 (AVC) available but not in use: the server's graphics policy is the default, AVC444 is not enabled. `mstsc` itself runs in a second session reached with FreeRDP 3.15 (`/gfx:AVC444`, protocol 0xA0701); that session sent the same frame rate and encoding time as the measured one in every run |
| Document | `rds-bench make-pdf --pages 200`: 200 synthetic pages of text, a grey band and a table |
| Input | 20 wheel notches a second for 20 s (400 notches), after 5 s of warm-up, then 10 s idle; the driver clicks into the window first. All 400 notches went out in every run, at most 100 ms late with mPDF (the agent shares the busy server) and 2 ms with Acrobat |
| mPDF | 0.22.0, build `a71c963de-step0` (the `feat/rds-bench` head when the measurement started; later commits change only the harness), started with `--zoom 100 --layout continuous --page 1`; `ui state` confirmed single-page continuous at 100 %. wgpu on WARP (`Microsoft Basic Render Driver`, Direct3D 12, `device_type: Cpu`), reduced effects on, 30 fps cap, 15 fps while scrolling |
| Acrobat | Adobe Acrobat (64-bit) 26.003.22110, running as Reader without a licence, opened with `/A zoom=100`. Processes counted: those in Acrobat's job, that is `Acrobat.exe`, its protected-mode child and, once it starts them, its WebView2 helpers (up to 19 processes); `AdobeCollabSync`, which Explorer starts at logon, is not among them. Its "100 %" draws the page about 15 % wider than mPDF's (Acrobat's own screen resolution setting) |
| Power PDF | not measurable on the VM: both trial installers (Standard and Advanced 2025.3) refuse Windows Server. The owner compares it on the real Remote Desktop server |

## Results

Each row is the median of three runs, run interleaved (mPDF default, mPDF `PDFCRAFT_SCROLL_FPS=0`,
Acrobat, three times, 30 s apart). The spread is (max − min) / median of the three gated metrics
(scroll CPU, output FPS, encoding time), and the step-0 gate is < 10 % for each.

| App | Setting | Client / codec | OS build | Scroll CPU (% of a core) | Output FPS | Skipped FPS (server) | Encoding ms | dwm CPU (% of a core) | Input delay p95 | p95 pass ms | GDI first → last | Spread (CPU / FPS / encoding) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| mPDF | default | mstsc loopback / RemoteFX, AVC not in use | 26100.1742 | 507 | 4.8 | 0 | 4 | 0 (mean 1.2) | not measured (admin-only counter) | 1.3 | 22 → 22 | 0.9 % / 0.8 % / 0 % |
| mPDF | `PDFCRAFT_SCROLL_FPS=0` | mstsc loopback / RemoteFX, AVC not in use | 26100.1742 | 508 | 4.7 | 0 | 4 | 0 (mean 0.9) | not measured (admin-only counter) | 1.3 | 22 → 22 | 2.3 % / 3.1 % / 0 % |
| Acrobat | default | mstsc loopback / RemoteFX, AVC not in use | 26100.1742 | 4.7 (runs: 4.7, 6.3, 4.7) | 20.4 | 0 | 2 | 2.3 (runs: 2.3, 0, 2.3) | not measured (admin-only counter) | — | 323 → 378 | **34 %** / 0.4 % / 0 % |
| Power PDF | — | — | — | not measurable on the VM (installer refuses Windows Server); the owner compares on the real Remote Desktop server | | | | | | | | |

`compare` says `repeatable: yes` for both mPDF groups and `repeatable: no` for Acrobat: its frame
rate and encoding time repeat, its CPU does not. Acrobat's scroll CPU is a few percent of one core,
and its one-second values are mostly 47–109 ms of CPU time with single spikes, so the median moves
between 4.7 and 6.3 % from run to run; the means over the scroll phase were 4.9, 7.3 and 4.5 %. The
direction is not in doubt (mPDF uses about 100 times as much), but the Acrobat CPU figure itself is
not repeatable to 10 % on this VM. (The first Acrobat series, with processes picked by name, gave
6.2, 1.5 and 6.2 %.)

Notes on the columns:

- **Scroll CPU** is the app's processes during the scroll phase, the median of one-second
  samples; 100 = one core busy. mPDF's 507 % is about two thirds of the VM's 8 cores: the whole
  server was 65–68 % busy while mPDF scrolled, against 2–7 % with Acrobat.
- **Idle CPU** (10 s after the last notch, not in the table): mPDF 0 %, Acrobat 6 % (5.5–6.3 %,
  median). Acrobat starts its WebView2 helpers (about 15 processes) at a moment that varies: in this
  series right after the last notch, which cost about 5 s of CPU time within two seconds, so the
  idle phase's mean was about 60 % of a core while its median stayed at 6 %.
- **Encoding ms** is RemoteFX's average encoding time, which the counter reports in whole
  milliseconds; its spread of 0 % is partly that rounding.
- **dwm CPU** is the session's own `dwm.exe`. Its one-second samples are mostly 0 with short
  bursts, so the median is 0; next to it is the mean over the scroll phase (median of the three
  runs). The `mstsc` client's own CPU was 2–5 % (mean) with mPDF and 0–16 % with Acrobat.
- **Input delay p95** is not measured: Windows lets only administrators read the *User Input
  Delay* counters, and neither the measuring user nor the measured apps were given those rights,
  since a firm user has none.
- **p95 pass ms** is mPDF's own 95th percentile pass time from `mpdf.log`, read from the
  five-second summaries that lie inside the scroll phase (median of those). It covers the pass
  from `begin_pass` to the end of `App::ui` only: not tessellation, not painting, not presenting.
- **GDI first → last** is the GDI objects of the process that owns the measured window for mPDF
  (one process), and for Acrobat the sum over the processes in its job, at the first and last
  reading of the measured part.
  Handles: mPDF 367 → 369; Acrobat (the processes in its job) about 880 → 1640.

## What the numbers say

- **mPDF's frame is the cost, not its interface code.** One pass of mPDF's interface takes about
  1.3 ms (p95), yet mPDF shows 4.8 frames a second while five cores are busy. The painter's log
  says why: each painted frame waits about 220 ms for the surface (`acquire`), the time WARP needs
  to draw it on the CPU. The page pictures themselves take 6–7 ms each.
- **The 15 fps scroll cap does not bind.** At under 5 frames a second mPDF never reaches it, so
  `PDFCRAFT_SCROLL_FPS=0` measures the same as the default (within the spread).
- **Acrobat sends four times the frames for a small fraction of the CPU.** 20.4 frames a second
  at 4.5–7 % of a core, with half mPDF's encoding time per frame.
- mPDF receives about 5 of the 20 wheel notches a second as separate wheel steps while its frames
  take this long, so a run covers fewer pages than the same input does in Acrobat.

## Runs left out

- One warm-up run of mPDF and one of Acrobat after each start of the measuring agent, discarded by
  rule.
- The check runs of the changed harness (one each of Notepad, mPDF and Acrobat) before the
  Acrobat series: the first builds of the job-object agent read no pid from the starter, and read a
  process with no GDI objects as a failed reading, which left Acrobat's GDI blank.
- Every run before the final series, measured with earlier versions of the harness (step0-…-1 to
  -12): they were what found the harness problems below, and their numbers agree with the table
  (mPDF 508–510 %, 4.8 fps, 4 ms; Acrobat 7.6 %, 20.6 fps, 2 ms), but the final series replaces
  them. The last of them (-10 to -12) lacked the session's name, so their RemoteFX numbers could
  not be tied to the measured session; the agent now asks `qwinsta` for it.
- Six mPDF runs started without `--page 1`: mPDF reopens a document where it was left, so each run
  began further down, and the third of each setting began at the last page and scrolled nothing
  (`pictures: none` throughout the scroll phase).
- Two mPDF runs in which the wheel reached an unfocused window: mPDF's page view scrolls with the
  wheel only while its window has the focus (Windows sends the wheel to the window under the
  cursor whether or not it has the focus, and Acrobat scrolls then). The driver now clicks into
  the window before it starts and stops a run whose app does not take the focus.
- Four mPDF warm-ups stopped because the driver took winit's small message window for mPDF's
  window; it now skips tool windows.
- Acrobat runs before its first-run prompts were settled. On this VM Acrobat asked to become the
  default PDF application in a modal dialog, opened its AI Assistant pane, offered to pin itself
  to the taskbar, and a helper (`CPInstCU.exe`) failed to start with an error box over the page.
  For the measured runs the default-application question was answered "no" in the user's
  settings, the generative AI features were switched off by the documented Acrobat policy,
  notifications were switched off for the measuring user, and the helper was kept from starting.
  The driver stopped the run on the default-application dialog ("the app's window is disabled by
  one of its own dialogs").

No run of the final series was dropped.

## Step 1: texture filtering without a sampler

Step 1 changes one thing: on a CPU adapter such as WARP, egui's pipeline reads the texels and
blends them itself instead of asking a sampler to filter them, which WARP emulates at a high cost
(egui fork `ca1117a7`, the revision measured; later fork commits add tests only;
[development.md](../development.md), section on software renderers).

Measured on 2026-12-04 with build `671e0756e-step1` (`feat/warp-texture-filtering`, which
carries the harness of `feat/rds-bench` at `7a01cb70b`), under the same conditions as step 0:
the same server, user, `mstsc` loopback client (graphics protocol 0xA0600, mode 0, AVC available
but not in use), document, arguments and input. The step-0 build `a71c963de-step0` ran as a
control in the same session, interleaved: one warm-up run, then six rounds (two series of three) of step 1 default,
step 1 `PDFCRAFT_SCROLL_FPS=0`, step 0 default and step 0 `PDFCRAFT_SCROLL_FPS=0`, 30 s apart.

| Build | Setting | Runs | Scroll CPU (% of a core) | Output FPS | Encoding ms | Wait for the surface (ms a painted frame) | p95 pass ms | Wheel steps a second |
|---|---|---|---|---|---|---|---|---|
| step 1 | default | 6 | **134** (127–141) | **10.5** (9.9–11.3) | 3.25 (3–4) | 81 | 1.4 | 10.3 |
| step 1 | `PDFCRAFT_SCROLL_FPS=0` | 6 | **133** (123–137) | **10.7** (9.9–10.8) | 4 (3–4) | 90 | 1.3 | 10.3 |
| step 0, same session | default | 5 | 509 (508–537) | 4.8 (4.6–4.8) | 4 (3–4) | 213 | 1.25 | 4.9 |
| step 0, same session | `PDFCRAFT_SCROLL_FPS=0` | 5 | 503 (482–523) | 4.8 (3.8–4.8) | 4 (3–4) | 212 | 1.3 | 4.7 |
| step 0, baseline above | default | 3 | 507 | 4.8 | 4 | about 220 | 1.3 | about 5 |
| step 0, baseline above | `PDFCRAFT_SCROLL_FPS=0` | 3 | 508 | 4.7 | 4 | about 220 | 1.3 | about 5 |

Each figure is the median of the runs, with the lowest and highest run in brackets. The wait for
the surface and the wheel steps come from mPDF's five-second summaries in `mpdf.log` during the
scroll phase (median per run, then median of the runs). Skipped frames, dwm CPU and idle CPU
were 0 in every row (for dwm the median of the runs; three single runs read 0.8–1.5 %), GDI
objects 22 → 22, and the `mstsc` client 0–5 % of a core.

- **Scroll CPU falls by about three quarters** (134 % against 509 % in the same session), and
  mPDF draws more than twice the frames (10.5 against 4.8 a second), so one frame costs about
  an eighth of the CPU it cost before. The wait for each frame's surface, the time WARP takes to
  draw it, falls from about 210 ms to 80–90 ms.
- **mPDF now takes about 10 of the 20 wheel notches a second** as separate steps, against about
  5, so the same input covers about twice the pages.
- **The 15 fps scroll cap still does not bind**: at about 10.5 frames a second
  `PDFCRAFT_SCROLL_FPS=0` measures the same as the default.
- **Same picture.** A screenshot job of each build at zoom 100 (`rds-bench png-diff`): step 1
  against step 0 differs by `max 0` (no pixel). One earlier step-0 screenshot differed from the
  other three by 24 pixels of the page-back arrow, which was still enabled when that shot was
  taken; that is the moment of the shot, not the drawing, and two step-0 shots differed by the
  same 24 pixels.
- **Repeatability.** `compare` says `repeatable: no` for every group in this session, the step-0
  controls included. Encoding time fails in every group: the counter reports whole milliseconds
  and this session's runs read 3 or 4 where the baseline's all read 4. Over the second three
  rounds, scroll CPU and frame rate repeat within 10 % for both step-1 settings (CPU 4.1 % and
  7.6 %, frames 8.2 % and 8.4 %); over all six they spread 10.5 % and 13.4 % (default) and
  10.1 % and 8.6 % (`PDFCRAFT_SCROLL_FPS=0`). One step-0 control (`PDFCRAFT_SCROLL_FPS=0`,
  first round) ran at 3.8 frames a second with a p95 pass of 4.9 ms, which points to load from
  elsewhere on the shared host during that run. The change (a quarter of the CPU, more than
  twice the frames) is many times larger than any spread.

Runs left out: two step-0 control runs (default in round 5, `PDFCRAFT_SCROLL_FPS=0` in round 6)
that the harness marked invalid because the busy server sent the last of the 400 notches after
the scroll phase had ended (one 54 ms late). The warm-up run is discarded by rule.

## Summarised again

The kept runs of step 0 and step 1 were summarised again with the harness that measures the
later steps. It counts the app's CPU only from intervals between two of the job's readings that
lie wholly inside a phase, where the earlier summaries also used intervals that reached into the
warm-up or the idle phase. The medians move by less than one counter step:

| Group | Scroll CPU before → again | Output FPS before → again | Encoding ms |
|---|---|---|---|
| Acrobat (baseline) | 4.7 → 4.7 | 20.4 → 20.4 | 2 → 2 |
| step 1 default | 134 → 134 | 10.5 → 10.5 | 3.25 → 3.25 |
| step 1 `PDFCRAFT_SCROLL_FPS=0` | 133 → 137 | 10.7 → 10.7 | 4 → 4 |
| step 0 control, default | 509 → 511 | 4.8 → 4.8 | 4 → 4 |
| step 0 control, `PDFCRAFT_SCROLL_FPS=0` | 503 → 506 | 4.8 → 4.8 | 4 → 4 |

Acrobat's idle CPU is 7.8 % of a core again, against 6 %: the idle phase is 10 s, so one
interval more or less moves it by more than at scrolling. The tables above keep the published
figures. The baseline's mPDF rows were measured before the app's job was recorded (no job
readings), so only their frame rate and encoding time can be summarised again: 4.8 and 4.7
frames a second, 4 ms, as published.

The raw runs are kept outside the repository.
