# Moving scrolled pixels on the CPU painter over Remote Desktop

Step 4 of the CPU painter (`apps/pdfcraft/src/soft/`): when the page view scrolls, the painter
moves the pixels it already drew instead of drawing them again, draws only the strip that comes
in, and lets the window move its own pixels on screen (`ScrollDC` in the vendored softbuffer,
patch 4 in [vendor/README.md](../../vendor/README.md)). Only the strip and the changed tiles are
copied to the window. Measured against step 3 ([rds-step3.md](rds-step3.md)) on the same test
machine, on 2026-12-05.

## Setup

| | |
|---|---|
| Server | the test VM of the baseline ([rds-baseline.md](rds-baseline.md)): Windows Server 2025 Standard, build 10.0.26100.1742, RDS Session Host, 8 cores, no GPU |
| Session | the local user without administrator rights, 100 % scale unless stated |
| Client | the loopback `mstsc` client (full screen, `127.0.0.2`) for the measurements; FreeRDP 3.15 from a Linux machine (`/gfx:AVC444`) for the graphics capture, the DPI check and the soak |
| Builds | step 4 = `36bcd59e3` (`feat/page-compositor`), step 3 = `9e316cce3` (`main` with the CPU painter), both release, not portable, no fonts build input |
| Layouts | BENCH: 1920×1080 session, window maximised, client 1920×1009, left panel open. Maximised: 2560×1440 session, client 2560×1369 |
| Document | the 200-page synthetic `rds-bench make-pdf` document, 100 % zoom, continuous |
| Harness | `rds-bench` scroll jobs: 5 s warm-up, 20 s of wheel notches, 10 s idle; step 4 and step 3 runs interleaved in one session, warm-up run discarded |

## Is the picture right?

A helper in the same session drove mPDF with real wheel input and, after each step, captured the
window's client area from the screen first, then mPDF's own buffer (`mpdf-cli ui screenshot`), then
the screen again, and compared them with `rds-bench png-diff`. The screen is captured first because
a screenshot request paints a frame, which could repair a wrong screen.

35 checks, every one `0 pixels differ`, after:

- opening; 10 notches at 5/s, 30 at 20/s, one notch, scrolling up;
- minimising for 3 s and restoring, then scrolling;
- scrolling under a topmost window covering the middle of the page view (compared outside the
  cover while still covered, then after closing it, then after scrolling again);
- a normal-sized window (1285×818), moved and resized (1484×781), maximised again, each scrolled;
- disconnecting for 30 s (`tsdiscon` from inside Windows) and reconnecting, then scrolling;
- locking for 25 s and reconnecting, then 30 notches at 20/s;
- reconnecting at 125 % scale (120 dpi, client 1920×991), scrolled slowly, fast and up, then back
  at 96 dpi;
- the maximised layout (2560×1369), scrolled fast and slowly.

While disconnected or locked mPDF wrote no frame. No `not redrawn`, panic or error line in the logs.

The diagnostics log's painter line says how many pixels the window moved itself
(`… Mpx moved on screen`). Every scrolling period of every step-4 run had it, with the moved area
at least the shifted area (for example 68.0 moved and 68.0 shifted per run at 5/s), so the
window's own move was taken throughout and the copy fallback was not seen.

## Measurements

Medians, with the single runs in brackets. Painter ms and Mpx come from the diagnostics log
(time per frame including the present; pixels drawn and copied to the window per frame), CPU is
mPDF's share of one core while scrolling. One CPU tick on this machine is about 1.6 points at 20 s.

### BENCH layout, 1920×1009

20 notches/s, 6 runs each:

| | step 4 | step 3 | step 4 / step 3 |
|---|---|---|---|
| painter ms/frame | 1.28 (1.13 1.53 1.67 1.23 1.30 1.27) | 1.42 (2.30 1.43 1.57 1.33 1.40 1.27) | 91 % |
| presented Mpx/frame | 0.565 | 0.751 | 75 % |
| drawn Mpx/frame | 0.354 | 0.538 | 66 % |
| scroll CPU % of a core | 19.5 (17.2 25.0 25.0 18.7 20.3 17.2) | 21.1 (29.7 21.9 21.9 18.8 20.3 17.2) | 92 % |
| output fps | 25.6 | 25.4 | |
| painter p95 ms | 2.35 | 2.45 | |
| input to present p95 ms | 32.8 | 29.0 | +3.8 ms |
| encoding ms / sent kbps | 4 / 672 | 4 / 689 | |

5 notches/s, 3 runs each:

| | step 4 | step 3 | step 4 / step 3 |
|---|---|---|---|
| painter ms/frame | 0.40 (0.40 0.40 0.40) | 0.43 (0.43 0.50 0.40) | 92 % |
| presented Mpx/frame | 0.087 | 0.236 | 37 % |
| drawn Mpx/frame | 0.066 | 0.236 | 28 % |
| scroll CPU % of a core | 3.2 (3.1 3.2 4.7) | 4.7 (4.7 6.2 4.7) | 68 % |
| output fps / painter p95 / input p95 | 6.94 / 1.1 / 36.6 | 6.94 / 1.5 / 36.9 | |

### Maximised, 2560×1369

20 notches/s, 6 runs each:

| | step 4 | step 3 | step 4 / step 3 |
|---|---|---|---|
| painter ms/frame | 1.73 (2.13 1.70 1.77 1.57 1.67 2.00) | 1.85 (2.00 1.87 1.67 1.83 1.80 1.93) | 94 % |
| presented Mpx/frame | 0.880 | 1.249 | 70 % |
| drawn Mpx/frame | 0.351 | 0.743 | 47 % |
| scroll CPU % of a core | 22.6 (26.5 20.3 23.5 18.7 21.9 23.4) | 21.9 (21.8 21.9 18.8 23.4 21.9 25.0) | 104 % |
| output fps / painter p95 / input p95 | 24.4 / 3.15 / 31.8 | 24.0 / 3.35 / 32.0 | |
| encoding ms / sent kbps | 5.25 / 540 | 5.25 / 562 | |

The CPU row is 0.7 points apart, under half a tick, with means of 22.4 and 22.1 and ranges that
overlap fully: run-to-run noise, not a difference.

5 notches/s, 3 runs each:

| | step 4 | step 3 | step 4 / step 3 |
|---|---|---|---|
| painter ms/frame | 0.50 (0.57 0.50 0.50) | 0.60 (0.63 0.60 0.50) | 83 % |
| presented Mpx/frame | 0.122 | 0.347 | 35 % |
| drawn Mpx/frame | 0.102 | 0.347 | 29 % |
| scroll CPU % of a core | 4.7 (4.7 3.1 4.7) | 3.2 (4.6 3.2 3.1) | one tick apart |
| output fps / painter p95 / input p95 | 7.90 / 1.4 / 36.5 | 7.94 / 1.9 / 37.2 | |

Idle CPU after scrolling was 0 in every run.

### Per frame

With `RUST_LOG=info,mpdf=trace` mPDF logs each frame it paints. Median scroll frame:

| | step 4 | step 3 |
|---|---|---|
| 1920, 20/s | 506,624 px in 1.38 ms | 790,336 px in 1.51 ms |
| 1920, 5/s | 86,528 px in 0.75 ms | 786,240 px in 0.93 ms |
| 2560, 5/s | 86,528 px in 1.16 ms | 1,085,760 px in 1.49 ms |
| quiet frame, 1920 / 2560, 5/s | 0.21 / 0.31 ms | 0.18 / 0.24 ms |

At 5 notches/s step 4 draws about 90 % fewer pixels per scroll frame but takes only about 20 %
less time. A fixed cost per frame dominates: marking what changed and moving the buffer, plus the
present itself (`ScrollDC`, the copies, `GdiFlush`). Quiet frames, five of every six at 5/s, are
about 20 % dearer than in step 3.

### What the client receives

FreeRDP's graphics messages during the 20 s of scrolling, BENCH layout (all ClearCodec):

| | surface commands | new bitmap Mpx | surface to surface | cache to surface |
|---|---|---|---|---|
| step 4, 20/s | 8,999 | 75.5 | 915 | 30,046 |
| step 3, 20/s | 8,445 | 70.7 | 854 | 27,193 |
| step 4, 5/s | 729 | 3.6 | 109 | 1,670 |
| step 3, 5/s | 714 | 3.6 | 114 | 1,671 |

On the wire the two steps look the same: the server's graphics pipeline already finds the scroll
in step 3's frames (surface-to-surface moves and cache hits). What step 4 saves is the work on the
server before the encoder: the area handed to Windows falls by 25–65 % and the painter's time by
6–17 %.

## Result against the gates

The gate for this step was set in two parts: at 20 notches/s each of painter time, presented
pixels and CPU no worse than step 3, and at 5 notches/s at most 50 % of step 3's painter time, 25 %
of its pixels and 85 % of its CPU.

- 20 notches/s: met in both layouts (the maximised CPU row within noise). Frame rate, latency and
  idle behaviour are unchanged.
- 5 notches/s: every row is at or below step 3, but the targets are not reached: painter time
  92 % and 83 %, presented pixels 37 % and 35 % (drawn 28 % and 29 %). CPU is 68 % at 1920 and one
  tick apart at 2560. These targets stay open; the fixed cost per frame above is where the time is.

## Soak

Two hours with mPDF open (12 cycles of 10 minutes, each turning the wheel 300 notches at 20/s,
then `Home` and two pictures: mPDF's buffer and the window as the screen shows it), FreeRDP as the
client, the session disconnected for 60 s after every 8 minutes connected (13 disconnects, 11
reconnects seen by the cycles):

- all 12 cycles complete, the window maximised at the start and at every capture; the buffer and
  screen pictures of cycles 2–12 are identical to cycle 1's;
- GDI objects 19 throughout, USER objects within 1, handles 306 at the start and 295 from the
  warm-up to the end (0 per hour);
- private memory 31 MiB at the start, then between 119.8 and 124.6 MiB after the 20-minute
  warm-up; slope 1.34 MiB per hour, peak 1.9 MiB over the warm-up;
- `rds-bench soak-summary --warmup-minutes 20`: flat;
- no `not redrawn`, panic or error line; the window's own move was taken in every scrolling
  period (48 painter lines with `moved on screen`).

The last cycle started 47 s late: it waited for the session to be connected again, as the harness
does.
