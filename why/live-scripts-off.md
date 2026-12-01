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

**The document-level scripts are not an exception, and not asked for either.** They hold the
functions a form's buttons call, so they are not held back for good: a document's script realm
runs them inside the first script that runs in it, which with automatic scripts off is the first
one the reader asks for (a button, a field, a link, the console). They get nothing from that
script. Whatever started them, they:

- keep what they define (functions, variables), for the scripts that are asked for;
- may change the form: field values, how a field looks or whether it shows, a `resetForm`, as
  one undo step with the script that started them; a field their calculations fill in is
  redrawn by its Format script, as after any script;
- never add, show or hide a page from a template;
- show no dialog: a message box is not put to the reader and answers as one nobody answered
  does, a question or a menu as a cancelled one;
- with automatic scripts off, have their messages and everything else they ask of the viewer
  (go to a page, zoom, focus a field, the field highlight, a beep, printing, Save As, a web page,
  submitting, another document, an attached file, a side panel) written to the console and not
  done; the layers they turn are not turned, and the script that started them reads them as
  the viewer shows them;
- may set timers, which wait for the setting like every timer.

With automatic scripts on they are the opening scripts, wherever they run: their messages are
shown afterwards, and the viewer does for them what it does for an opening script (the field
highlight, the zoom, a field's focus, the page shown) and nothing else. A layer they turn is
turned, as one a page's open action turns is: how the document is shown, not the document. The
script that started them reads it as they left it, and a layer both turned is as that script
left it. The rule is
`settle_initializer` in `crates/engine/src/js.rs`; the script realm reports what they asked for
apart from the asked-for script's own (`Outcome::initial`), and is told whether they may turn
layers (`Job::unasked_layers`, which every caller sets from the setting).
Pinned by `the_document_scripts_get_none_of_the_rights_of_the_script_that_started_them`,
`a_document_script_turns_a_layer_on_opening` and
`a_document_script_turns_no_layer_while_automatic_scripts_are_off`.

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
