# The CPU painter over Remote Desktop: behaviour on Windows

How the CPU painter (`apps/pdfcraft/src/soft/`) behaves on a Remote Desktop Session Host without a
graphics adapter: which painter starts where, what happens when presenting fails, how the window
is redrawn after it was hidden, and what session changes do to it. Checked on the same test
machine as the baseline ([rds-baseline.md](rds-baseline.md)) and the first CPU painter
measurement ([rds-trial.md](rds-trial.md)), on 2026-12-05.

Three builds of `feat/cpu-painter` were measured: `d436b463a` for the behaviour sections up to
"Unit tests on the server", `8778c3b16` for "Measurement, fuzzing and soak", and `7d51e90d6`, the
code as merged, for "Re-check of the code as merged". That code has later changes in the present
path than the two earlier builds: a restart needs presents failing for at least 3 seconds, queued
GDI copies are flushed after each present (a failed flush counts as a failed present), a redraw
Windows never delivers is asked for again only a bounded number of times, and the restart hands
over through the recovery folder (see "Restart on wgpu"). The re-check covers them.

## Setup

| | |
|---|---|
| Server | the test VM of the baseline: Windows Server 2025 Standard, build 10.0.26100.1742, RDS Session Host, 8 cores, no GPU (Microsoft Basic Display Adapter) |
| Session | the local user without administrator rights, 1920×1080, 100 % scale unless stated |
| Client | FreeRDP 3.15 from a Linux machine (`/gfx:AVC444`); the loopback `mstsc` client (full screen, `127.0.0.2`) for the painter choice and the reconnect checks |
| mPDF | build `d436b463a` of `feat/cpu-painter`, release, not portable, no options beyond those named |
| Documents | copies of the 200-page synthetic `rds-bench make-pdf` document only |
| Comparison apps | Notepad and Adobe Acrobat (64-bit) 26.003.22110 (as Reader) |

How it was observed:

- mPDF's own log with `RUST_LOG=info,mpdf=debug` (one `presented kept pixels {rect}` line per area
  copied from the kept pixels) or `info,mpdf=trace` (also one `painted … pixels` line per frame
  drawn), and the diagnostics log on the Desktop.
- A small helper in the same session, outside the repository, that writes a timeline per window:
  maximised or minimised, window and client rectangle, DPI, minimise start and end, session
  switch notifications (lock, unlock, connect, disconnect), display setting changes, and the
  process's GDI and USER object counts once a second.
- Screen captures of the whole session, compared with `rds-bench png-diff`.

winit writes no line per window message, so `RUST_LOG=winit=trace` shows nothing about
`WM_DPICHANGED`, `WM_DISPLAYCHANGE` or `WM_WINDOWPOSCHANGED`. The order of events below comes from
the helper's timeline next to mPDF's own lines.

## Which painter starts

| Session | Started with | `ui state` `renderer` | Diagnostics header |
|---|---|---|---|
| Remote Desktop (FreeRDP) | nothing | `software` | `remote session: yes`, `glass session: remote`, `hardware adapter: no`, `renderer: software (CPU painter, remote session without a graphics adapter)` |
| Remote Desktop (FreeRDP) | `PDFCRAFT_RENDERER=wgpu` | `wgpu` | the same three lines, then `renderer: wgpu; adapter: Microsoft Basic Render Driver (Cpu, Dx12)` |
| Remote Desktop (loopback `mstsc`) | nothing | `software` | as the first row |
| Console | nothing | `wgpu` | `remote session: no`, `glass session: local`, `hardware adapter: no`, wgpu on the Microsoft Basic Render Driver |

The console row: the user's Remote Desktop session was moved to the console from inside Windows
(`tscon <id> /dest:console`), and a second window was started there with `--new-window`. Nobody
sat at the machine's console.

`ui state` still has the older `reduced_effects.software_renderer` field, which says whether the
GPU adapter is a software rasteriser: `true` on wgpu on WARP, `null` on the CPU painter, where no
adapter is used.

## Faults

`PDFCRAFT_SOFTWARE_FAULT` makes the painter fail on purpose. No case crashed.

| Fault | What happened |
|---|---|
| `probe` | `the CPU painter didn't start: PDFCRAFT_SOFTWARE_FAULT=probe made the probe fail; drawing with wgpu`, then wgpu on WARP in the same process; `ui state` says `wgpu` |
| `present` | one `the window was not redrawn: PDFCRAFT_SOFTWARE_FAULT: presenting failed on purpose`, then `the window's presenter was made anew`; the window came up fully drawn and stayed on the CPU painter |
| `panic` | the panic is logged as an internal error, then `the window was not redrawn: the painter panicked: …` and `the window's presenter was made anew`; the window came up fully drawn (its capture is identical to the `present` case) |
| `present-twice@20`, one saved and one edited document | a new process on wgpu, see below |
| `present-twice@20` without `LOCALAPPDATA` | the restart is refused, see below |

### Restart on wgpu

How a restart works in the code as merged:

- **When.** A failed present makes the presenter anew, and the frame is tried again after a
  growing pause (50 ms, then longer). Windows refuses a copy for a moment as the session locks,
  disconnects or shows its secure desktop (a UAC prompt, Ctrl+Alt+Del); that is ridden out. A
  restart is asked for only when presents have kept failing for at least 3 seconds, with nothing
  presented in between (and at least two failures). If a new presenter can't be made at all, the
  restart is asked for at once.
- **What is kept.** Typing not yet in its document goes in first, as on Save. Every document with
  unsaved changes then gets a recovery snapshot through the same path as autosave's crash
  recovery (password values are not written), also when autosave is off. The paths of the saved
  documents are written to a list of this restart's own in the recovery folder, best effort.
- **The new process** starts with `PDFCRAFT_RENDERER=wgpu`, so it never restarts a second time, and
  with `--restart-files <list>`. It opens those paths as it opens any file (one that is gone gives
  the usual message), offers the unsaved changes through its usual recovery question, and doesn't
  reopen the last session on top of them. It takes over the single-instance socket from the
  closing window, so a later double-click on a file still goes to it.
- **What is dropped**, as on a normal quit: documents with no unsaved change that are in no file
  (a compare report, an attachment in its own tab), files still opening or waiting for their
  password, the Combine files list and the images waiting in "Create PDF from images". Files
  another launch hands over while the window is getting ready to restart are not opened either;
  each is named in the log.
- **Refused.** If an unsaved change can't be kept (typing that can't go into its document, text in
  no document, a snapshot that can't be written), mPDF doesn't restart: the window and its
  documents stay, the painter keeps trying, and the app is asked again after a growing pause
  (2 s up to 60 s).

**Measured on the earlier build `d436b463a`**, which restarted on the second failure in a row and
handed the saved documents to the new process on its command line. Started with `saved.pdf` and
`edited.pdf`, the second rotated once so it had unsaved changes, and
`PDFCRAFT_SOFTWARE_FAULT=present-twice@20`:

- 0 ms: `the window was not redrawn …`, `the window's presenter was made anew`;
- 67 ms: the second failure, `asking the app to get ready for a restart`;
- 84 ms: `getting ready to restart: …` (the app's answer); 118 ms: `restarting on wgpu: …`;
- 119 ms: the new process starts and draws its first pass 143 ms after its start, on wgpu on WARP.

The new window opened `saved.pdf` once (one tab) and asked whether to restore the unsaved
documents, offering `edited.pdf`. Restoring it gave the document with both rotations. Nothing was
opened twice. The new process, started from the release build, which has no console, ran
normally and wrote its own log. 0.25 s after its start it took the single-instance socket over,
and a later launch with a third PDF, as a double-click on a file starts it, handed the file to
that window and ended (exit code 0).

With the build as merged, the same fault restarts about 3 seconds after the first failure instead
of 67 ms, and the saved documents come from the restart's list instead of the command line.
Measured with that code (`7d51e90d6`), the fault set off by the session locking or disconnecting:
the restart was asked for 3.6 seconds after the first failure, the new process started on wgpu
right after, and once the session was back it showed the saved document again and offered the
edited one for recovery. Details in "Re-check of the code as merged".

Every launch, also one that only hands its files over, moves `mpdf.log` to `mpdf.1.log` before it
knows whether it will show a window, so the running window goes on writing to the renamed file.
This is how mPDF already behaves on `main`, not something of the CPU painter.

### Refused restart

The same on `d436b463a` with `LOCALAPPDATA` removed from the environment, so there is no recovery
folder:

- `unsaved changes in edited.pdf could not be kept for a restart; not restarting`;
- `the app refused to restart (…), attempt 1; the window stays and is painted as it can be, the app
  is asked again in 2s at the earliest`.

The window and both documents stayed, one process. The next presents worked: six more rotations
over the following minute were each drawn and presented (the painter summaries count them), and
`ui state` still listed `edited.pdf` as unsaved.

## Redrawing from the kept pixels

The window maximised, the document open, mPDF at `RUST_LOG=info,mpdf=trace`.

| What | Paints | CPU |
|---|---|---|
| Idle, 60 s | no line at all in the log: no frame, no copy of kept pixels | 16 ms in 60 s (0.03 % of a core) |
| Another window moved over it, moved away, closed | no copy of kept pixels: the desktop compositor keeps the window's picture. One ordinary frame (60,480 pixels) when mPDF lost the focus to the other window | — |
| Minimised 10 s, then restored, three times | while minimised nothing; on each restore two copies of the whole window from the kept pixels (`presented kept pixels PixelRect { x0: 0, y0: 0, x1: 1920, y1: 1009 }`), 3 to 5 ms apart, and no frame drawn | 0 to 16 ms in each 10 s minimised |
| 200 size changes in 18 s (restored window) | one whole frame per size | GDI objects 19 → 19 and USER objects 16 → 16, sampled every 20 sizes |
| Client disconnected, 62 s | nothing | 31 ms (0.05 %) |
| Client connected again | two whole frames (2.0 and 1.9 Mpx), no copy of kept pixels: see below | 78 ms in the 21 s after |

Captures after the three restores differ from each other only in the clock (43 pixels). After
every case the window was fully drawn, with nothing black or stale. Apart from the double copy on
restore, nothing was copied or drawn again for the same event, and nothing repeated in a loop.

**Reconnect.** The session's screen comes back first without the taskbar's work area (client area
1920×1057) and, about 0.08 s later, with it (1920×1009). The window changes size twice and is
drawn whole each time, which is right: the kept pixels have the old size.

**Restore.** The second copy is redundant: one for the window being shown again, one for Windows'
paint request that follows. It costs one copy of 1920×1009 pixels per restore.

## Session changes

| Change | While it lasts | Afterwards | mPDF's log |
|---|---|---|---|
| Lock (in the session; it stays connected and shows the lock screen) | no frame, no paint; 31 ms CPU in 58 s (0.05 %) | unlocked at the lock screen with the password through the client: no paint needed, the capture differs from the one before only in the clock and the tray | nothing |
| Disconnect and reconnect | as above | drawn whole twice, correct | nothing |
| Moved to the console | — | window resized to the console's 1280×800 screen and drawn whole at once, correct | nothing |
| Back from the console over Remote Desktop | — | drawn whole twice, correct | nothing |

Lock and disconnect don't change whether the session is remote, so no line is expected for them.

**Moving to the console and back was not noticed in the log of this build.** It read whether the
session is remote only when the window changed size, changed scale or was shown again. On the move
to the console the only size change came 0.19 s before Windows reported the console connection,
when the session still counted as remote, and no later event read it again; the move back was then
compared with that old value. The picture and the CPU were right in both directions.

From build `8778c3b16` on, the session is read on resize, scale change, uncover and
focus, and once more 1.5 s after each of them, so a late console connection is still seen. A
change writes `session became local` or `session became remote`, and the frame pacing follows it.
There is no timer beyond that one later read. Windows' own session notifications
(`WTSRegisterSessionNotification`) are not used, as they would need `unsafe`. The check with that
build is in "Session change after the fix" below: one line each way.

### Order of events

| Event | Timeline |
|---|---|
| Minimise | minimise start; window at −32000, no size; nothing drawn |
| Restore | minimise end; window back at its maximised rectangle; two whole copies of kept pixels |
| Disconnect | session disconnect, session lock; one small frame (the window losing the focus) |
| Reconnect | session connect; session unlock; size 1920×1057 and a whole frame; display settings changed; size 1920×1009 and a whole frame |
| Lock | session lock; nothing else |
| Unlock | session unlock; nothing else |

## Maximised windows on reconnect

The earlier measurement saw a maximised mPDF window come back from a reconnect no longer maximised
([rds-trial.md](rds-trial.md), "Correctness"). Four windows were maximised in one session at the
same time: mPDF on the CPU painter, mPDF on wgpu, Notepad and Acrobat. Then the client was
disconnected and connected again in these ways:

| Reconnect | All four maximised afterwards |
|---|---|
| FreeRDP at the same size (once with all four; the CPU painter window alone also in two earlier reconnects) | yes |
| FreeRDP at 1600×900, then at 1920×1080 again | yes, each filling the new screen |
| FreeRDP at 125 % scale (`/scale-desktop:125`; every window went from 96 to 120 DPI), then at 100 % again | yes |
| loopback `mstsc`, full screen, taking the session over from FreeRDP, then twice disconnected and connected again | yes |

It did not happen with either mPDF build, nor with Notepad or Acrobat, so there is no trace of it
to explain. Nothing in mPDF's window handling showed up as a cause.

## Unit tests on the server

The app's unit tests (`tests::`) were run from the test executable on the server, without a
checkout. With this build 168 pass and 4 fail; the executable of `main` at `c4e9ea5f6` fails the
same 4 (75 pass). Three read `Cargo.lock` from the source tree, which isn't on the server
(`vendor_provenance_egui_wgpu_catch_errors_identity`, `vendor_provenance_egui_wgpu_surface_fit_identity`,
`winit_carries_the_windows_11_monitor_scale_fix`); one expects the machine's animation setting to
be on, and the server has it off (`motion::tests::the_answer_is_the_systems_animation_effects_setting`).
They fail for the machine, not for this change.

## Measurement, fuzzing and soak

Build `8778c3b16` of `feat/cpu-painter` (label `8778c3b16-step3`), release, not portable, on the
same server and session as above, 2026-12-05. Harness: `rds-bench` from `main` (`c4e9ea5f6`), the
app in a Windows job object, CPU from the job's own accounting, mPDF's control channel open
(`--control-cli`). Document: the 200-page synthetic `bench.pdf`, zoom 100 %, continuous layout,
page 1. Plan: 5 s warm-up, 20 s of 20 wheel notches a second, 10 s idle.

### Scrolling against the trial

The plain trial runs of the earlier measurement ([rds-trial.md](rds-trial.md): 17.2 % median,
runs 15.7 to 20.3 %) do not pass `compare`'s repeatability check, so the trial
(`7e8b0432b-trial-modal`) was measured again in the same session, alternating with the step-3
build run by run. Client: the loopback `mstsc`, full screen, as for the trial. One warm-up run of
the step-3 build was discarded; then six rounds of step 3 and trial. No run was dropped.

| Build | Scroll CPU (% of a core), median (min–max) | Output FPS | Encoding ms | Painter p95 ms | Input to present p95 ms | CPU ms per frame sent | Sent kbit/s |
|---|---|---|---|---|---|---|---|
| step 3 | **19.5** (17.2–20.3), mean 19.3 | **25.1** (24.6–25.3) | 4 (3.5–5) | **2.5** (2.0–2.6) | **31.9** (29.0–33.3) | 7.8 (6.9–8.3) | 676 (660–694) |
| trial, same session | 20.3 (17.2–25.0), mean 20.3 | 24.9 (24.7–25.3) | 4 (4–4.5) | 2.4 (2.3–3.2) | not logged by the trial | 8.1 (6.9–10.0) | 651 (625–682) |

Per run, step 3: 20.3, 18.7, 17.2, 20.3, 18.8, 20.3 %; trial: 17.2, 25.0, 20.3, 18.8, 20.3, 20.3 %.
Both draw and present the same per frame (0.54 Mpx drawn, 0.75 Mpx presented). Every run of both
builds reached the document's last page at the end of the scroll phase, as in the trial
measurement, and idle after scrolling was 0 % in every run.

**Repeatability.** `compare` says `repeatable: no` for both sets of six, as for the trial before:
the job's CPU moves in steps of about 1.6 points (one 15.6 ms tick a second), and the runs spread
over two (step 3) or five (trial) such steps; step 3's encoding time also spreads (one run 3.5 ms,
one 5 ms, the others 4). Frame rate repeats within 3 %.

#### Gate

| Gate | Result |
|---|---|
| Scroll CPU ≤ 1.1 × the trial | **met like for like**: 19.5 % against 20.3 % for the trial measured alongside in the same session (0.96 ×). Against the median of the earlier trial measurement ([rds-trial.md](rds-trial.md), 17.2 %) it is 1.14 ×, above the limit. That reference was measured in another session and did not repeat: the trial measured again here came out at 20.3 %, and the ranges overlap fully (17.2–20.3 against 15.7–20.3). The like-for-like comparison is the verdict. |
| Output ≥ 25 frames a second | **met**: median 25.1; two of six runs at 24.6, as low as the trial's lowest (24.7) |
| Painter p95 ≤ 10 ms | **met**: 2.45 ms median of the six runs (2.0 to 2.6 ms) |
| Input to present p95 ≤ 50 ms | **met**: 31.9 ms median, 33.3 ms at most |
| Every run valid by the progress check | **met**: page and zoom moved in every run, no dialog held the window |

**The painter stays single-threaded.** The design allowed painting on a pool of threads if one
thread could not keep up. With a painter p95 of 2.45 ms, a quarter of the 10 ms limit and a small
part of the 40 ms between frames at 25 a second, a pool would add threads, synchronisation and
memory per session for no visible gain, on servers where many sessions share the processors. The
runs on one processor below draw at the same cost per frame.

### On one processor

Six rounds of each build limited to the first logical processor (`--affinity 1`), in the same
session. Not a gate.

| Build | Scroll CPU | Output FPS | Painter p95 ms | Input to present p95 ms | CPU ms per frame |
|---|---|---|---|---|---|
| step 3 | 17.2 (15.7–20.3) | 24.7 (24.4–25.3) | 2.2 (1.9–2.9) | 32.2 (30.9–33.1) | 7.0 |
| trial, same session | 17.2 (14.1–21.9) | 25.3 (24.7–25.4) | 2.2 (2.1–3.2) | — | 6.8 |
| trial, earlier ([rds-trial.md](rds-trial.md)) | 18.8 (17.2–18.8) | 25.0 | 2.6 | — | 7.4 |

On one processor the step-3 painter does the same work as on all eight, at the same cost per
frame as the trial.

### Idle, minimised, disconnected and locked

Each as an `rds-bench` job with a short scroll (20 notches in 1 s) and 80 s of idle, so the
counters and the app's job accounting run the whole time; mPDF at `RUST_LOG=info,mpdf=trace` (one
log line per frame drawn). A helper in the session minimised the window or locked the session
about 5 s into the idle phase; for the disconnect, the loopback client was closed. Measured over
the 60 s starting 5 s after that.

| State | CPU in 60 s | Frames drawn | Copies of kept pixels | Painter summaries |
|---|---|---|---|---|
| Idle, window visible | 15 ms (0.03 % of a core) | 0 | 0 | 0 |
| Minimised | 31 ms (0.05 %) | 0 | 0 | 0 |
| Client disconnected | 47 ms (0.08 %) | 0 | 0 | 0 |
| Session locked | 47 ms (0.08 %) | 0 | 0 | 0 |

**Gate met**: 0 frames and below 1 % of a core in all four. On the disconnect and the lock, one
small frame (60,480 and 54,784 pixels) was drawn 0.2 to 0.7 s after the change, when the window
lost the focus; nothing after that.

The minimised run's job ended with the window still open: the harness asks the app to close
(`taskkill` without force) and waits 10 s. Repeated by hand: a minimised mPDF ignores the first
close request with this build, with the same build on wgpu, and with the trial build alike, and
closes on a second one. It is not the CPU painter's doing; it is noted for its own fix.

### What the server sends while scrolling

One scroll run with FreeRDP 3.15 as the client (`/gfx:AVC444`, `/log-level:TRACE`), the loopback
`mstsc` closed first so it could not take the session back, the window maximised at 1920×1009.
The client's clock was 0.438 s behind the server's (0.417 to 0.456 s, from three readings before
and three after the run, round trip about 0.97 s); the log was cut to the 20 s scroll phase with
that offset.

| Build | Frames sent | SurfaceToSurface | New bitmaps (WireToSurface1 / 2) | New bitmap pixels | Cache to surface | Solid fills |
|---|---|---|---|---|---|---|
| step 3 | 26.3 a second, ≈ 526 | 842 | 8,427 ClearCodec + 12 uncompressed / 138 progressive | 72.9 Mpx (3.6 Mpx a second, 0.14 Mpx a frame) | 27,872 | 865 |
| trial ([rds-trial.md](rds-trial.md)) | 25.9 a second, ≈ 520 | 897 | 8,791 ClearCodec + 10 uncompressed / 144 progressive | 74 Mpx (0.14 Mpx a frame) | 29,480 | 880 |

The server sends step 3's scrolling exactly as it sent the trial's: one or two surface-to-surface
copies a frame and about 0.14 Mpx of new tiles. In this run mPDF took 18.8 % of a core at 26.3
frames a second, 4 ms encoding.

A first capture is left out: mPDF opened that run in a 1440×920 window (see "Soak" for why). It
showed the same per frame (851 surface-to-surface copies, 0.14 Mpx of new tiles a frame, 26.2
frames a second).

### Generated sequences

The property test that builds frames incrementally and compares them with a full repaint ran with
`PROPTEST_CASES=10000` (release, Linux) on `fdf3ab20d`, whose painter and composer code is the
same as this build's: 5 tests passed, 0 failed, in 164 s. **Gate met**: no mismatch.

### Session change after the fix

With this build the bench session was moved to the console from inside Windows (`tscon … /dest:console`,
run as SYSTEM) and back with the loopback client, an mPDF window open. The log has exactly one
line each way:

| Move | Windows' event | mPDF's line |
|---|---|---|
| to the console | session reconnected to the console at 02:43:19.099 | `session became local` at 02:43:19.277 (0.18 s later) |
| back over Remote Desktop | console session disconnected at 02:43:46.532, reconnected over Remote Desktop at 02:43:46.976 | `session became remote` at 02:43:46.927 (0.40 s after the disconnect) |

Times in UTC from the server's session manager log and mPDF's own log.

### Soak

24 cycles of 20 minutes (8 hours, 03:46 to 11:46 local time), as an `rds-bench` soak job, one mPDF
window open the whole time. Each cycle turns the wheel 300 notches, goes back to page 1 and takes
two pictures: mPDF's own buffer (`ui screenshot`) and the window from the session's screen. The
loopback `mstsc` was closed first; FreeRDP from the Linux machine was the only client. A loop
there kept it connected for 20 minutes, ended it (a disconnect), waited 60 s and connected again:
22 disconnects, the first 20 minutes after the first cycle began. Clock offset server − client
+0.446 s at the start and +0.439 s at the end. `rds-bench soak-summary --warmup-minutes 60`:

| Measure | Result |
|---|---|
| GDI objects | 19 from start to end (range 0) |
| USER objects | 16 (17 for two minutes in the warm-up; range 0 after it) |
| Handles | 306 at the start, 295 after the warm-up and at the end (0 an hour) |
| Private memory | 28 MiB at the start, 117 MiB after the warm-up, 131 MiB at the end: 1.5 MiB an hour (limit 2), peak 9.7 MiB over the warm-up's (limit 32) |
| Cycles | all 24 complete, each started within 1.6 s of its plan, 300 notches each; 21 cycles found the session reconnected since the cycle before |
| Pictures | cycles 2 to 24: buffer and screen captures identical to cycle 2's, pixel for pixel (`png-diff`: 0 pixels differ), 22 reconnects in between |
| `the window was not redrawn` | none in mPDF's log or the diagnostics log |
| Crash | none: one process from start to end, closed when the job asked |

**Verdict: resources flat, pictures correct after every reconnect; `soak-summary` says
`flat: false` for one reason only.** GDI, USER, handles and memory are flat, no present failed
and nothing crashed, over 24 cycles and 22 disconnects. The pictures of cycles 2 to 24 are
identical pixel for pixel. Cycle 1's differ in size alone (1440×920, all later ones 1920×1009),
which is what turns the summary to `flat: false`: mPDF had opened the window "maximised" but at
1440×920, and the first reconnect resized it to fill the screen, where it stayed. The cause is in
the saved settings, not the painter: earlier checks on this machine had closed mPDF while
minimised or disconnected, which saved its normal window size as 64×64; with that, the window
opens marked maximised at 1440×920, on wgpu just as on the CPU painter. After the soak the saved
size was set back by hand and the window opened at 1920×1009 again. That window bug is fixed in a
separate change. The soak is accepted on what it checks for: leaks, a stale picture after a
reconnect, a failed present and a crash.

Two things this turned up, neither from the CPU painter (both happen on wgpu too):

- closing mPDF while it is minimised or the session is disconnected saves a 64×64 normal window
  size, and the next start opens "maximised" at 1440×920 instead of filling the screen;
- a minimised mPDF ignores the first close request (see the idle section).

### Verdict

| Gate | Result |
|---|---|
| Scrolling: CPU ≤ 1.1 × trial, ≥ 25 frames a second, painter p95 ≤ 10 ms, input to present p95 ≤ 50 ms, runs valid | met, the CPU like for like (0.96 × the trial measured alongside; 1.14 × the earlier, non-repeatable trial median) |
| Idle, minimised, disconnected, locked: 0 frames, < 1 % | met (0.03 to 0.08 %) |
| 10,000 generated sequences: no mismatch | met |
| Soak 8 h: `flat: true`, no `the window was not redrawn`, no crash | accepted: resources flat over 24 cycles and 22 disconnects, pictures identical from cycle 2 to 24, no failed present, no crash; `flat: false` only from cycle 1's window size (a saved 64×64 window size from earlier checks, a separate window bug) |

## Re-check of the code as merged

Build `7d51e90d6` of `feat/cpu-painter`, release, not portable, on the same server, 2026-12-05,
with the same harness and method as "Measurement, fuzzing and soak", shorter.

**Scrolling.** Loopback `mstsc`, one warm-up run discarded, then three rounds alternating with
`8778c3b16` in the same session:

| Build | Scroll CPU (% of a core), median (runs) | Output FPS | Painter p95 ms | Input to present p95 ms |
|---|---|---|---|---|
| `7d51e90d6` | 20.3 (25.0, 20.3, 18.8) | 24.5 (24.2–25.1) | 2.7 (2.6–3.0) | 29.9 (28.8–32.5) |
| `8778c3b16`, same session | 21.8 (21.9, 18.8, 21.8) | 24.6 (24.5–25.3) | 2.7 (2.4–2.8) | 29.1 (26.8–30.5) |

Against `8778c3b16`'s measurement above (19.5 %, 25.1 frames a second, 2.45 ms, 31.9 ms) that is
4 % more CPU, 2 % fewer frames, a painter p95 0.25 ms higher and a lower input to present p95: no
regression beyond the spread of the runs. Both builds stayed just under 25 frames a second in this
session. One zoom run each (Ctrl held around the notches) did the same work on both builds:
`7d51e90d6` 124 % of a core at 18.9 frames a second, `8778c3b16` 109 % at 17.5.

**Idle, minimised, disconnected and locked**, measured as before: 15, 16, 31 and 62 ms of CPU in
60 s, no frame drawn in any of them. As before, one small frame when the window lost the focus
right after the disconnect and the lock.

**Restart on wgpu.** `PDFCRAFT_SOFTWARE_FAULT=present-twice@25` with `saved.pdf` and `edited.pdf`
open, a page of the second rotated, then the session locked (in one run) or disconnected (in
another) at 32 s. The first failed present was the focus frame 0.1 s (lock) or 0.5 s (disconnect)
after the change. The restart was asked for 3.6 s after it in both runs, the app was ready 30 ms
later, and the new process started on wgpu at once. Once the session was back, the new window had
`saved.pdf` open and asked whether to restore `edited.pdf`; restored, it was the edited document
with its unsaved change. Each run logged the failure once (`the window was not redrawn`, the
injected fault) and `restarting on wgpu` once; the new process logged no failure.

**Several sessions.** Started in two Remote Desktop sessions at the same time, mPDF chose the CPU
painter in both. One of the sessions was moved to the console: the running window logged `session
became local` 1.3 s later, a second window started there chose wgpu, and the move back logged
`session became remote`. Minimised and restored three times, the window drew nothing while
minimised and came back from its kept pixels each time, with identical pictures.

**Soak, 90 minutes.** 9 cycles of 10 minutes, FreeRDP only, disconnected for 60 s every 8 minutes
(9 disconnects; cycles 2 to 9 each took their pictures after a reconnect). Every cycle complete;
the pictures of cycles 2 to 9 are identical to cycle 1's, pixel for pixel, all 1920×1009. GDI 19
and USER 16 throughout, handles 295 from the end of the warm-up to the end, no `the window was not
redrawn`, no crash. Private memory went up and down between 116 and 124 MiB after the 20-minute
warm-up, with its lows level. `soak-summary --warmup-minutes 20` says `flat: false` for one
reason: over 70 minutes that up and down fits a growth of 2.1 MiB an hour, just above the limit of
2 that is meant for the 8-hour soak; the 8-hour soak of `8778c3b16` above came to 1.5 MiB an hour.
