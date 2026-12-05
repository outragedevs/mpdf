# The CPU painter over Remote Desktop: behaviour on Windows

How the CPU painter (`apps/pdfcraft/src/soft/`) behaves on a Remote Desktop Session Host without a
graphics adapter: which painter starts where, what happens when presenting fails, how the window
is redrawn after it was hidden, and what session changes do to it. Checked on the same test
machine as the baseline ([rds-baseline.md](rds-baseline.md)) and the first CPU painter
measurement ([rds-trial.md](rds-trial.md)), on 2026-12-05.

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

Measured before the handoff was simplified: the relaunch now names no files and the new process
reads the saved documents' paths from the recovery folder, so the lines about handing files to the
closing window below describe the earlier build. The restart is to be measured again.

Started with `saved.pdf` and `edited.pdf`, the second rotated once so it had unsaved changes. The
first present after 20 s (a second rotation) failed, and so did the first after the presenter was
made anew:

- 0 ms: `the window was not redrawn …`, `the window's presenter was made anew`;
- 67 ms: `the window can't be presented: … also with a new presenter; asking the app to get ready
  for a restart`;
- 84 ms: `getting ready to restart: …` (the app's answer); 118 ms: `restarting on wgpu: …`;
- 119 ms: the new process starts, with `PDFCRAFT_RENDERER=wgpu` among its switches, and draws its
  first pass 143 ms after its start, on wgpu on WARP.

The new window opened `saved.pdf` once (one tab) and asked whether to restore the unsaved
documents, offering `edited.pdf`. Restoring it gave the document with both rotations. Nothing was
opened twice. The recovery folder held one snapshot, of `edited.pdf`.

The new process is started from the release build, which has no console: no console host was
created for it and it ran normally, so it was started with no standard handles to inherit. Its own
log was written. Its first attempt to hand its files to the closing window was turned away
(`couldn't hand the files to the running PdfCraft …; opening a new window`), and 0.25 s later it
took the single-instance socket over (`single instance: this window now takes files from later
launches`).

A later launch with a third PDF, as a double-click on a file starts it, handed the file to that
window and ended (exit code 0); no second window appeared. The file opened as a tab once the
recovery question was answered.

Every launch, also one that only hands its files over, moves `mpdf.log` to `mpdf.1.log` before it
knows whether it will show a window, so the running window goes on writing to the renamed file.
This is how mPDF already behaves on `main`, not something of the CPU painter.

### Refused restart

The same with `LOCALAPPDATA` removed from the environment, so there is no recovery folder:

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

**Moving to the console and back is not noticed in the log.** mPDF reads whether the session is
remote when the window changes size, changes scale or is shown again, and writes `session became
local` or `session became remote` when that changes. On the move to the console the only size
change came 0.19 s before Windows reported the console connection, when the session still counted
as remote, and no later event read it again; the move back was then compared with that old value.
The picture and the CPU were right in both directions; the frame pacing is chosen at start and
does not follow the session anyway. So the log line is all that is missing. Ways to close it, none
taken here:

1. read the session state again on more of winit's events (focus, a move, the first frame after a
   resize), so a late console connection is still seen;
2. read it at most once a second from the event loop while the window is shown;
3. register for Windows' session notifications (`WTSRegisterSessionNotification`), which needs
   `unsafe` or a new wrapper;
4. leave it: the line is information only.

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

Raw logs, captures and the helper stay in the gitignored `plan/rds-runs/`.
