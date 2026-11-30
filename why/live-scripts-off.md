# Why scripts in documents do not run on their own

**Decision:** scripts that a document would run by itself (when it opens, when a page is shown or
left, on a timer, when the pointer passes over a form field) are off by default in mPDF and are
enabled by a setting. What the user starts on purpose, such as a form button or a field
calculation, keeps working. Decided by the owner on 2026-11-30.

**Where the line is for a form field:** moving the pointer over a field is part of looking at the
page, so its Mouse Enter and Mouse Exit scripts are among those that wait for the setting. A
press and a release on it, giving it the focus (a click, Tab) and taking the focus away, and
typing into it are the reader's own doing, and their scripts run as before. A document whose
hover script was held back gets the same notice as one whose opening or page script was.

**Why:** mPDF opens files from strangers, and the office rarely needs documents that act by
themselves. The feature arrived with v0.22.0, and three review rounds in a row found defects in
it: unbounded work on the interface thread, state attached to the wrong field, lost events.

**So:** do not turn the default on, and do not carry over an upstream change that does. New kinds
of automatic script go behind the same switch.

**One exception, on purpose:** the opening scripts of an XFA form (initialize, layout:ready and
its calculations) run while automatic scripts are off, and stop only with the main JavaScript
switch. They are part of reading such a form, as v0.21.1 already did: without them it opens with
its default and calculated values missing, the sections its scripts hide left open to typing, and
its repeating rows not laid out (18 of the engine's XFA tests fail when the call is skipped).
They can change only the form's own values, visibility and rows, inside fixed limits; they
cannot print, save, open a link or a file, or move the focus, and they have no timers and no page
actions. While automatic scripts are off, the message boxes, the beep and the field-highlight
setting they ask the viewer for go to the console and are not shown. The call is in
`crates/engine/src/open.rs` (`xfa::on_open`), pinned by the test
`xfa_opening_scripts_run_with_automatic_scripts_off_and_reach_only_the_form`. Do not gate it,
and do not widen what it may reach.
