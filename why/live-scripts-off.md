# Why scripts in documents do not run on their own

**Decision:** mPDF does not run the scripts a document would run by itself: when it opens or
closes, when a page is shown or left, on a timer, when the pointer passes over a form field,
before or after saving and printing. What the user starts on purpose, such as a form button or a
field calculation, works. On 2026-11-30 the owner had these scripts turned off by default behind a
setting; on 2026-12-01 the owner had the code, the setting and its notice removed.

**Why:** mPDF opens files from strangers, and the office rarely needs documents that act by
themselves. The feature arrived with v0.22.0, and the review rounds that followed kept finding
defects in it: unbounded work on the interface thread, state attached to the wrong field, lost
events. Code nobody turns on still has to be kept correct.

**So:** do not add such a script, and do not carry over an upstream change that does. A settings
file that still has the key `automatic_scripts` loads; the key means nothing. The scripts and
their `/AA` entries stay in the file as they are. `app.setTimeOut` and `app.setInterval` return
an object and do nothing else, so a script that calls them goes on.

**Where the line is for a form field:** moving the pointer over a field is part of looking at the
page, so its Mouse Enter and Mouse Exit scripts never run. A press and a release on it, giving it
the focus (a click, Tab) and taking the focus away, and typing into it are the reader's own
doing, and their scripts run.

**The document-level scripts are not an exception, and not asked for either.** They hold the
functions a form's buttons and calculations call, so a document's script realm runs them inside
the first script that runs in it (a button, a field, a link, the console). They get nothing from
that script. Whatever started them, they:

- keep what they define (functions, variables), for the scripts that are asked for;
- may change the form: field values, how a field looks or whether it shows, a `resetForm`, as
  one undo step with the script that started them; a field their calculations fill in is
  redrawn by its Format script, as after any script;
- never add, show or hide a page from a template;
- show no dialog: a message box is not put to the reader and answers as one nobody answered
  does, a question or a menu as a cancelled one;
- have their messages and everything else they ask of the viewer (go to a page, zoom, focus a
  field, the field highlight, a beep, printing, Save As, a web page, submitting, another document,
  an attached file, a side panel) written to the console and not done; the layers they turn are
  not turned, and the script that started them reads them as the viewer shows them.

The rule is `settle_initializer` in `crates/engine/src/js.rs`; the script realm reports what they
asked for apart from the asked-for script's own (`Outcome::initial`). Pinned by
`the_document_scripts_get_none_of_the_rights_of_the_script_that_started_them` and
`a_document_script_turns_no_layer`; that nothing else runs, by
`a_document_runs_none_of_its_scripts_by_itself` in the interface and
`a_document_runs_none_of_its_scripts_by_itself_and_keeps_them` in the engine.

**One exception, on purpose:** the opening scripts of an XFA form (initialize, layout:ready and
its calculations) run, and stop only with the main JavaScript switch. They are part of reading
such a form, as v0.21.1 already did: without them it opens with its default and calculated values
missing, the sections its scripts hide left open to typing, and its repeating rows not laid out
(18 of the engine's XFA tests fail when the call is skipped). They can change only the form's own
values, visibility and rows, inside fixed limits; they cannot print, save, open a link or a file,
or move the focus, and they have no timers and no page actions. The message boxes, the beep and
the field-highlight setting they ask the viewer for go to the console and are not shown. The call
is in `crates/engine/src/open.rs` (`xfa::on_open`), pinned by the test
`xfa_opening_scripts_run_and_reach_only_the_form`. Do not gate it, and do not widen what it may
reach.
