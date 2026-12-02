# Why mPDF does not support XFA forms

**Decision:** mPDF neither lays out XFA forms (`/AcroForm /XFA`, static or dynamic) nor runs their
scripts (XFA JavaScript or FormCalc), and it does not read, write, import or export their data. The
owner decided on 2026-12-01 to cut the feature; it went on 2026-12-02 (`pdfcraft-xfa`, the XFA and
FormCalc parts of `pdfcraft-js`, and their engine, tool and interface code, about 34,000 lines).

**Why:** the office rarely receives XFA forms, Adobe has deprecated XFA and PDF 2.0 dropped it,
and the code was large, ran scripts from documents, and kept producing review findings that had to
be fixed to stay safe.

**So, for a PDF with an XFA form:**

- It opens as the file is; nothing is laid out and nothing runs. A notice says that XFA forms are
  not supported (the notice bar, in German too, Document Properties, `doc_info` `xfa_warnings`).
  The notice shows beside the bars that take the notice bar's place (a signature's status, a
  file changed on disk): filling a signed static form changes only its AcroForm.
- The engine's XFA notes are typed (`pdfcraft_engine::XfaNote`, `XfaEdit`): the tools and the
  command line read their English `Display` form, and the desktop words them in its own language
  (`crates/ui-egui/src/xfa_text.rs`, German in `LOCAL_DE`). Text the document supplies (packet
  names, what an earlier layout left out) is passed on as it is.
- One classification, `pdfcraft_engine::XfaForm`, decides what the notice bar, Document
  Properties, `doc_info` and `mpdf-cli info` call the form: `static` (the pages are the form:
  AcroForm fields of its own, or Designer's `dynamicRender` forbidden), `dynamic` (a dynamic form
  that carries a fallback AcroForm) or `placeholder` (nothing but the template).
- A static form fills as an ordinary form. Its XFA data is not read into the fields nor written
  from them, so a viewer that reads XFA may show the old data; the notice says so. Before Flatten
  fields takes the XFA out, the desktop asks, saying that the XFA data goes and any values in it
  that differ from the visible fields are lost; the tools say it in their result. mPDF does not
  read the data to compare it (an attempt to do so was dropped: it was XFA reading again).
- A dynamic form shows its fallback form, or only the file's placeholder page.
- What an earlier PdfCraft layout recorded it left out (`/PCXfaLayout /Warnings`) is shown on
  opening.
- The desktop's Flatten fields question is bound to the document and edit it was asked for: a
  stale confirmation flattens nothing and says so.
- Saving keeps every XFA packet as it was (fidelity: unknown data is preserved).
- Import data refuses an XDP or XFA datasets file with an error before any field changes
  (`pdfcraft_xfdf::DataError::XfaData`): read as plain XML, its element names would be taken
  for field names. Into an XFA form, plain XML is taken only as the XML export writes it (a
  `<fields>` root declaring the xfdf-transition namespace).
- An Action Wizard run does not flatten a static XFA form's fields (nobody is there to confirm
  the data loss): the step skips the file and the run says so.
- Only an edit that has to removes the XFA, and says what went: applying redactions
  (`pdfcraft_redact`), flattening the fields of a form that has fields of its own, and
  `Edit::XfaToStatic` (`xfa_to_static`). One engine function (`xfa_strip`, behind
  `Document::xfa_flatten`) decides for every flatten and convert path: the XFA may go for a form
  an earlier PdfCraft laid out (a saved layout, its `/PCXfaLayout` mark a dictionary, even where
  `/NeedsRendering true` was kept for Adobe's viewers), or for one with fields of its own in `/AcroForm /Fields` that neither
  `/NeedsRendering` nor a config with `dynamicRender` required marks as dynamic (widgets adopted
  from the pages alone never count). An unlaid dynamic form keeps it. Packet names are resolved
  when stored indirectly (`pdfcraft_forms::xfa::xfa_packets`). Flattening decides afterwards, from what
  the flattener reports it drew (`pdfcraft_edit::flatten_counted`): the XFA goes only when at
  least one of those own fields was drawn into the page and none was left behind; otherwise it
  stays and the note counts what was drawn and left. Flattening removes a widget only when its
  appearance was drawn into the page; every other one stays a field, whatever its value, and
  counts as left. What is baked in is what the viewer shows: fields left to the viewer
  (`/NeedAppearances`, or no stored appearance for their value) are drawn first, as the display
  draws them. The config packet's `dynamicRender` is read once per packet and cached on the
  document, so field edits decode nothing. A note on an edit that kept the XFA starts "XFA form, last edit:", not "XFA
  removed:". Applying redactions, sanitizing and
  removing the form fields as hidden information say the XFA loss in their desktop summary. The function is `pdfcraft_forms::xfa::strip`.
- Files an earlier PdfCraft laid out keep their pages and fields; the forms layer still reads the
  private keys it wrote there (round check boxes, date fields, image buttons), and `strip` removes
  them.

Do not bring XFA layout, scripts or data handling back, and do not carry over an upstream change
that does. The behaviour is pinned by the tests in `crates/engine/src/xfa_form.rs`,
`crates/forms/src/xfa.rs` and `crates/ui-egui/tests/it/xfa.rs`.
