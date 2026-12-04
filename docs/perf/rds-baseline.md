# Scrolling over Remote Desktop: the step-0 baseline

What scrolling a long PDF costs on a Remote Desktop Session Host, measured before any change to
mPDF's renderer. Later steps compare against these numbers. They show a direction on one test
machine; they are not acceptance numbers for the firm's servers.

Measured on 2026-12-04 with `apps/rds-bench` (how it works: [development.md](../development.md),
section on rds-bench).

## Setup

| | |
|---|---|
| Server | the test VM: Windows Server 2025 Standard, build 10.0.26100.1742, RDS Session Host, 8 cores (AMD Zen 5, AVX2 and AVX-512), 12 GiB, no GPU (Microsoft Basic Display Adapter). The 8 cores are the VM's; the host is shared with other VMs, so the numbers are a direction, not acceptance |
| Session | a local user without administrator rights, 1920×1080, 32-bit colour |
| Client | `mstsc` on the same server, connected to `127.0.0.2` (loopback), full screen; the firm uses `mstsc`. Graphics protocol 0xA0600, mode 0, H.264 (AVC) available but not in use: the server's graphics policy is the default, AVC444 is not enabled. `mstsc` itself runs in a second session reached with FreeRDP 3.15 (`/gfx:AVC444`, protocol 0xA0701); that session sent the same frame rate and encoding time as the measured one in every run |
| Document | `rds-bench make-pdf --pages 200`: 200 synthetic pages of text, a grey band and a table |
| Input | 20 wheel notches a second for 20 s (400 notches), after 5 s of warm-up, then 10 s idle; the driver clicks into the window first |
| mPDF | 0.22.0, build `a71c963de-step0` (the `feat/rds-bench` head), started with `--zoom 100 --layout continuous --page 1`; `ui state` confirmed single-page continuous at 100 %. wgpu on WARP (`Microsoft Basic Render Driver`, Direct3D 12, `device_type: Cpu`), reduced effects on, 30 fps cap, 15 fps while scrolling |
| Acrobat | Adobe Acrobat (64-bit) 26.003.22110, running as Reader without a licence, opened with `/A zoom=100`. Processes counted: `Acrobat`, `msedgewebview2`, `AdobeCollabSync`. Its "100 %" draws the page about 15 % wider than mPDF's (Acrobat's own screen resolution setting) |
| Power PDF | not measurable on the VM: both trial installers (Standard and Advanced 2025.3) refuse Windows Server. The owner compares it on the real Remote Desktop server |

## Results

Each row is the median of three runs; the spread is (max − min) / median of the three gated
metrics (scroll CPU, output FPS, encoding time), and the step-0 gate is < 10 % for each.

| App | Setting | Client / codec | OS build | Scroll CPU (% of a core) | Output FPS | Skipped FPS (server) | Encoding ms | dwm CPU (% of a core) | Input delay p95 | p95 pass ms | GDI first → last | Spread (CPU / FPS / encoding) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| mPDF | default | mstsc loopback / RemoteFX, AVC not in use | 26100.1742 | 508 | 4.8 | 0 | 4 | 0 (mean 1.6) | not measured (admin-only counter) | 1.3 | 22 → 22 | 1.1 % / 3.6 % / 0 % |
| mPDF | `PDFCRAFT_SCROLL_FPS=0` | mstsc loopback / RemoteFX, AVC not in use | 26100.1742 | 510 | 4.8 | 0 | 4 | 0 (mean 1.1) | not measured (admin-only counter) | 1.3 | 22 → 22 | 1.4 % / 1.1 % / 0 % |
| Acrobat | default | mstsc loopback / RemoteFX, AVC not in use | 26100.1742 | 7.6 | 20.6 | 0 | 2 | 0 (mean 2.5) | not measured (admin-only counter) | — | 323 → 333 | 8.9 % / 0.5 % / 0 % |
| Power PDF | — | — | — | not measurable on the VM (installer refuses Windows Server); the owner compares on the real Remote Desktop server | | | | | | | | |

`compare` says `repeatable: yes` for all three groups.

Notes on the columns:

- **Scroll CPU** is the app's processes during the scroll phase, the median of one-second
  samples; 100 = one core busy. mPDF's 508 % is about two thirds of the VM's 8 cores: the whole
  server was 66 % busy while mPDF scrolled, against 2–9 % with Acrobat.
- **Idle CPU** (10 s after the last notch, not in the table): mPDF 0 %, Acrobat 3 %.
- **Encoding ms** is RemoteFX's average encoding time, which the counter reports in whole
  milliseconds; its spread of 0 % is partly that rounding.
- **dwm CPU** is the session's own `dwm.exe`. Its one-second samples are mostly 0 with short
  bursts, so the median is 0; next to it is the mean over the scroll phase (median of the three
  runs). The `mstsc` client's own CPU was 2–5 % (mean) with mPDF and 1–18 % with Acrobat.
- **Input delay p95** is not measured: Windows lets only administrators read the *User Input
  Delay* counters, and neither the measuring user nor the measured apps were given those rights,
  since a firm user has none.
- **p95 pass ms** is mPDF's own 95th percentile pass time from `mpdf.log`, read from the
  five-second summaries that lie inside the scroll phase (median of those). It covers the pass
  from `begin_pass` to the end of `App::ui` only: not tessellation, not painting, not presenting.
- **GDI first → last** is the app's GDI objects at the first and last reading of the measured part.
  Handles: mPDF 390 → 392; Acrobat (all its processes) 6644 → 7471.

## What the numbers say

- **mPDF's frame is the cost, not its interface code.** One pass of mPDF's interface takes about
  1.3 ms (p95), yet mPDF shows 4.8 frames a second while five cores are busy. The painter's log
  says why: each painted frame waits about 220 ms for the surface (`acquire`), the time WARP needs
  to draw it on the CPU. The page pictures themselves take 6–7 ms each.
- **The 15 fps scroll cap does not bind.** At under 5 frames a second mPDF never reaches it, so
  `PDFCRAFT_SCROLL_FPS=0` measures the same as the default (within the spread).
- **Acrobat sends four times the frames for a sixtieth of the CPU.** 20.6 frames a second at
  7.6 % of a core, with half mPDF's encoding time per frame.
- mPDF receives about 5 of the 20 wheel notches a second as separate wheel steps while its frames
  take this long, so a run covers fewer pages than the same input does in Acrobat.

## Runs left out

- One warm-up run of mPDF and one of Acrobat after the measuring user's logon, discarded by rule.
- Six mPDF runs (three per setting) started without `--page 1`: mPDF reopens a document where it
  was left, so each run began further down, and the third of each setting began at the last page
  and scrolled nothing (`pictures: none` throughout the scroll phase). One of them also followed
  the previous run after 5 s instead of 30 s. All six were replaced by the runs in the table.
- Two earlier mPDF runs in which the wheel reached an unfocused window: mPDF's page view scrolls
  with the wheel only while its window has the focus (Windows sends the wheel to the window under
  the cursor whether or not it has the focus, and Acrobat scrolls then). The driver now clicks
  into the window before it starts.
- Acrobat runs before its first-run prompts were settled. On this VM Acrobat asked to become the
  default PDF application in a modal dialog, opened its AI Assistant pane, offered to pin itself
  to the taskbar, and a helper (`CPInstCU.exe`) failed to start with an error box over the page.
  For the measured runs the default-application question was answered "no" in the user's
  settings, the generative AI features were switched off by the documented Acrobat policy,
  notifications were switched off for the measuring user, and the helper was kept from starting.
  The driver stopped the run on the default-application dialog ("the app's window is disabled by
  one of its own dialogs").

Raw runs stay in the gitignored `plan/rds-runs/`.
