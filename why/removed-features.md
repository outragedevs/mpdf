# Why mPDF removed some of PdfCraft's features

**Decision:** the owner went through PdfCraft's features on 2026-12-01 and chose which ones the
office does not use. Those are taken out of mPDF entirely: the code, the menu and palette entries,
the automation tools and the tests. Removed so far:

- **Export to PowerPoint, HTML and Markdown.** Export to Word and RTF stay. Copy with formatting
  still puts an HTML fragment on the clipboard (`crates/export/src/clip.rs`).
- **Creating PDFs from Office documents through LibreOffice.** Word, Excel, PowerPoint,
  OpenDocument and RTF files are refused like any file mPDF can't convert; Word and Excel save
  PDFs themselves. mPDF no longer starts another program on a file it was given.
- **3D models.** Adding a U3D or PRC model and drawing one headlessly (`model_add`,
  `model_render`) are gone. A 3D annotation in a PDF shows its poster and is saved unchanged.
- **Presentation mode.** Full screen no longer plays page transitions (`/Trans`) or turns pages
  by their display time (`/Dur`), and transitions can't be set (`page_transition_set`) or listed
  by `doc_info`. Full screen itself stays: one fitted page at a time, keys and clicks turn pages,
  a still pointer hides. The entries stay in the file.
- **Showcase PDF and README screenshots.** `cargo xtask demo-pdf` (which downloaded fonts and ran a
  browser), `cargo xtask screenshots`, the `shot` example, `assets/demo/` and `docs/images/` are
  gone. Screenshots for checking a change come from the control channel (`--control`).
- **GIF, PCX and JPEG 2000 files.** Create PDF, Combine files, Add Image, stamps, watermarks and
  image fields take PNG, JPEG, TIFF and BMP; a GIF, PCX or JPEG 2000 file is refused like any file
  mPDF can't convert. Images of these kinds inside a PDF still show, print and save unchanged, and
  an XFA form still shows a GIF its data holds. A JPEG 2000 picture PdfCraft added earlier still
  copies and pastes within its own document, but not into another. A custom stamp an earlier
  version saved from such a file stays in the library, greyed, with a hint to create it again
  from a PNG, JPEG, TIFF or BMP image; it can't be placed, can be deleted, and its saved bytes
  are kept as they are. Saved signature images were always PNG or JPEG. A file that starts like
  one of these images is that image unless it opens as a PDF: a GIF with `%PDF-` in a comment
  is a GIF, a PDF with bytes like a GIF's before its header is a PDF, and one that asks for a
  password goes to the password prompt. Choosing such an image to
  replace a file already chosen leaves none chosen, so the earlier one is not used by mistake.
- **Measuring.** The distance, perimeter and area tools, drawing scales, snapping, the
  measurement panel, CSV export and the `measure_*` tools are gone, with the `pdfcraft-measure`
  crate. Measurement annotations another program made still show, can be moved, restyled or
  deleted like other comments, and are saved unchanged. Shift still holds a line or polygon level
  or plumb while drawing a comment.
- **Form field detection.** Prepare a form no longer finds the blanks, lines and boxes of a
  printed or scanned form and adds fields there (`form_detect_fields`, the Action Wizard step
  Detect form fields); fields are added by hand. A saved action that had that step loads without
  it.
- **Fonts installed on the machine.** The interface no longer falls back to an installed font for
  characters no embedded face has (they show as boxes), and the viewer no longer draws a Chinese or
  Korean font a PDF does not embed with an installed face (that text draws nothing on screen, as it
  already did in exports and printing). `PDFCRAFT_SYSTEM_FONTS` is gone. Embedded fonts and the
  craft-fonts faces stay, Japanese included.
- **Tesseract as a second OCR engine.** Recognize text no longer runs an installed `tesseract`
  program or merges two engines' readings (Automatic, ROVER, confidence weighted); the Engine and
  Combine engines choices, the `engine` and `strategy` tool arguments and `PDFCRAFT_TESSERACT` are
  gone. The built-in ocrs engine reads alone, as it did by default. If another engine is ever
  needed, it is to be attached through an API (owner's note).
- **Print-production tools.** Fix hairlines, Convert colours, Add printer marks (and Remove
  printer marks) and the print readiness report are gone, with `doc_fix_hairlines`,
  `doc_convert_colours`, `doc_printer_marks` and `print_readiness`. Printer marks already in a
  file stay as page content. Printing in grey still converts the copy sent to the printer
  (`crates/engine/src/spooler.rs`), so the colour conversion code in `crates/edit` stays for that.
- **App-managed print colour.** `doc_print` no longer converts the printed pictures into a
  printer's ICC profile (`color_management`, `color_profile`, `rendering_intent`,
  `black_point_compensation`, `driver_color_off`), and `print_color_profiles` is gone with
  `crates/print/src/colour.rs`. The print dialog never offered it. The printer manages colour.
  craft-cms stays for PDF/A, through `pdfcraft-preflight`'s own pin.
- **The browser build.** mPDF no longer builds for WebAssembly: the web front end
  (`apps/pdfcraft-web`), its OCR worker (`apps/pdfcraft-ocr-worker`), printing and OCR through the
  browser, the host-page hooks, `packaging/web`, `cargo xtask wasm` and `cargo xtask
  web-worker-link` are gone, and so are the code paths that existed only for that build. The
  browser build fetched files and models over the network, which mPDF does not do.
- **Linux and the BSDs.** mPDF is built for macOS and Windows only (owner: "Tylko macOS i
  Windows"). The Linux and FreeBSD packages (AppImage, Flatpak, deb, rpm, tarballs, desktop entry,
  metainfo, hicolor icons) and the code that ran only there are gone: the XDG settings and
  appearance portal, the Wayland GPU and title-bar detection, GNOME text scaling, the
  per-display single-instance socket, the dbus/xdg-open reveal, latched middle-button
  auto-scroll and case-insensitive picker globs. Code shared by all Unix systems stays, because
  macOS uses it. The app-drawn title bar in the interface stays, unused, until the tab strip is
  reworked. The workspace still compiles and its tests pass on Linux, so development and
  headless testing can run there (owner, 2026-12-04). Nothing is packaged or released for it:
  the file rename, font folders and the single-launch check take their Unix or plain paths there,
  and a rename on a drive with neither a no-replace rename nor hard links is refused, also in the
  dialog.
  Case-insensitive (casefolded) Linux file systems are not supported by this development build:
  a rename that changes only letter case may report success there while the old spelling stays.
- **Interface languages other than English, German and Polish.** The build embeds only the
  German and Polish catalogs of craft-i18n, and Preferences offers Auto, English, Deutsch and
  Polski. A settings file that names another language (one PdfCraft wrote) changes to the
  operating system's language when that is English, German or Polish, and otherwise to Auto,
  which starts in German; setting one through the control channel is refused with the list of codes. Right-to-left
  interface handling for Arabic, Kurdish and Persian labels and the Turkish case rules went with
  them. Dates in form fields keep all their languages (Preferences ▸ Date format ▸ Language), and
  right-to-left file names and document text still lay out correctly.
- **The Acrobat parity checklist.** `parity/acrobat-features.toml` and `cargo xtask parity` (a
  step of `cargo xtask ci`) are gone; mPDF no longer measures itself against Acrobat feature by
  feature. Every user-facing feature still needs an automation tool with an end-to-end test
  (AGENTS.md §3). The percentages in `docs/target-app-parity.md` are the last ones measured.
- **Bates numbering.** Add Bates numbering (Edit and Organize pages), numbering across files
  (`doc_bates_multi`) and the `<<Bates Number…>>` token of headers and footers are gone; a header
  or footer with that token, and a call to `doc_bates_multi`, are refused saying so (the dialog
  under the box that holds it, before OK). Page numbers
  and dates in headers and footers stay. Bates numbers already in a file stay as page content, and
  Remove header and footer takes away those mPDF or PdfCraft drew.
- **OCR Verify.** Scan & OCR ▸ Correct recognized text, the four-pane screen for reviewing and
  correcting the words a recognition read with low confidence, is gone, with its per-language
  user dictionary and the tools `ocr_words`, `ocr_review_apply` and `ocr_dictionary` (their
  headless counterpart, which nothing else used); a call to one is refused saying so. A
  dictionary folder an earlier version wrote (`…/mPDF/Dictionary`) is left on disk and no
  longer read.
- **Editable OCR output.** Recognize text no longer writes a new document of visible text
  (Output ▸ Editable text, `ocr_recognize` with `output_mode` "editable" and `out`); a call
  that asks for it is refused saying so, and an Editable text choice saved in the preferences
  is ignored. Searchable OCR stays as it was: invisible text over the page image, in the open
  document or, for several files, in searchable copies.
- **The PDF Optimizer window and the space audit.** Optimize PDF (File ▸ Optimize PDF…, Advanced
  optimization) with its Images, Discard Objects, Discard User Data and Clean Up panels, Audit
  space usage, Document Properties ▸ Space Audit and `doc_audit_space` are gone; a call to
  `doc_audit_space` is refused saying so. Reduce file size (one click), `doc_optimize` with all
  its settings and `doc_batch` stay, and so does the optimization engine (`crates/optimize`,
  `crates/engine/src/optimizer.rs`) they share.
- **Placeholder tools.** All tools no longer lists entries that did nothing in this build, with
  their "Planned", milestone and "AI" marks: Use print production (Output preview, Preflight; Set
  page boxes stays under Organize pages), the AI assistant (Summarize, Ask about this document,
  Translate: mPDF makes no network connections, so no provider can exist), Document actions
  under Use JavaScript (its Console and Document JavaScripts entries now open the JavaScript
  console and the document's scripts, which work), Add search index, Spreadsheet (.xlsx) and
  PostScript / EPS export, Encrypt with certificate, Timestamp, Make accessible, Archive
  documents, Fix reading order, Save as PDF/X, Save as PDF/UA and Preflight; the accessibility
  tools that work (the checker and its report, automatic tagging, the Tags panel with the reading
  order, alternate text) stay. Organize pages no
  longer shows Page templates, nor Format text the Bulleted list and Numbered list buttons. Every
  entry left works, so none carries a "Ready" mark any more; Cloud and Stamp under Add comments,
  marked planned though they worked, now run like the others.

**Why:** every feature is code to review, dependencies to update and behaviour to keep working on
the office's servers. A feature nobody uses only costs that.

**So:** do not carry a removed feature back from upstream, and drop upstream changes that only
touch one. A PDF that holds content a removed feature made still opens, shows what it can and
saves unchanged. A call to an automation tool mPDF removed, or a `command_run` or
`command_batch` step with a command id it removed, is refused with an error that names the
removal (`crates/automation/src/retired.rs`), not reported as unknown.
