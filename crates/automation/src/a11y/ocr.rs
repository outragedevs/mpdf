use super::{Args, Automation, Result, ToolError, Value, child, failed, json, with_warnings, write_atomic};

impl Automation {
    /// The settings every OCR tool shares: dpi, language, the four preprocessing flags, the skip
    /// flags and the output mode — each named exactly as its tool schema says. An unknown mode
    /// is an honest error, never a silent
    /// fallback: a tool run must not quietly do something other than what it was asked.
    pub(crate) fn ocr_settings(&self, a: &Args) -> Result<pdfcraft_engine::ocr::OcrSettings> {
        use pdfcraft_engine::ocr::OutputMode;
        let mut settings = pdfcraft_engine::ocr::OcrSettings::default();
        if let Some(d) = a.opt_num("dpi")? {
            settings.dpi = d.clamp(72.0, 600.0) as f32;
        }
        if let Some(l) = a.opt_str("language")? {
            if !pdfcraft_engine::ocr::LANGUAGES.iter().any(|x| x.0 == l) {
                return Err(ToolError::InvalidArgs(format!(
                    "unsupported language {l:?} (supported: {})",
                    pdfcraft_engine::ocr::LANGUAGES.iter().map(|(c, _)| *c).collect::<Vec<_>>().join(", ")
                )));
            }
            settings.language = l.into();
        }
        if let Some(m) = a.opt_str("output_mode")? {
            settings.output_mode = match m.trim().to_ascii_lowercase().as_str() {
                "searchable" | "searchable-image" | "searchable_image" => OutputMode::Searchable,
                "editable" | "editable-text" | "editable_text" => OutputMode::EditableText,
                other => return Err(ToolError::InvalidArgs(format!("unsupported output mode {other:?} (searchable or editable)"))),
            };
        }
        for (key, flag) in [
            ("auto_rotate", &mut settings.auto_rotate),
            ("deskew", &mut settings.deskew),
            ("denoise", &mut settings.denoise),
            ("binarize", &mut settings.binarize),
        ] {
            if let Some(on) = a.opt_bool(key)? {
                *flag = on;
            }
        }
        for (key, flag) in [
            ("skip_text_pages", &mut settings.skip_text_pages),
            ("skip_text_files", &mut settings.skip_text_files),
            ("force_ocr", &mut settings.force_ocr),
        ] {
            if let Some(on) = a.opt_bool(key)? {
                *flag = on;
            }
        }
        Ok(settings)
    }

    /// The optional `region` argument ([x0, y0, x1, y1] in points from the top-left of the
    /// displayed page) as the job's pixel crop, at the resolution that page is really read at.
    /// A region reads exactly one page.
    fn ocr_region(
        &self,
        a: &Args,
        id: pdfcraft_engine::DocId,
        page: usize,
        settings: &pdfcraft_engine::ocr::OcrSettings,
    ) -> Result<Option<[f32; 4]>> {
        const BAD: &str = "region must be [x0, y0, x1, y1] in points";
        let Some(v) = a.get("region") else { return Ok(None) };
        let arr = v.as_array().ok_or_else(|| ToolError::InvalidArgs(BAD.into()))?;
        if arr.len() != 4 {
            return Err(ToolError::InvalidArgs(BAD.into()));
        }
        let mut pts = [0.0f64; 4];
        for (i, x) in arr.iter().enumerate() {
            pts[i] = x.as_f64().filter(|f| f.is_finite()).ok_or_else(|| ToolError::InvalidArgs(BAD.into()))?;
        }
        let scale = f64::from(
            self.session.ocr_job(id, &[page], settings.clone()).ok_or_else(|| failed("the document could not be read"))?.render_scale(page),
        );
        let px: Vec<f32> = pts.iter().map(|p| scale * p).map(|p| if p.is_finite() { p } else { 0.0 }).map(|p| p as f32).collect();
        Ok(Some([px[0], px[1], px[2], px[3]]))
    }

    /// The per-page result entries the OCR tools return: recognised text or why the page was
    /// passed over. The text itself is only echoed when the document allows copying; the
    /// counts and metadata always are.
    fn ocr_pages_json(found: &[pdfcraft_engine::ocr::OcrPage], include_text: bool) -> Vec<Value> {
        found
            .iter()
            .map(|p| match &p.skipped {
                Some(why) => json!({ "page": p.page + 1, "skipped": why }),
                None => {
                    let mut page = json!({ "page": p.page + 1, "words": p.words.len(), "already_on_page": p.already_on_page });
                    // The editable output's substitution warnings (characters no font could
                    // show) are part of the result: reported per page, never dropped.
                    if !p.notes.is_empty() {
                        page["notes"] = json!(p.notes);
                    }
                    if include_text {
                        page["text"] = json!(p.text());
                    }
                    page
                }
            })
            .collect()
    }

    pub(crate) fn ocr_recognize_files(&mut self, a: &Args) -> Result<Value> {
        let settings = self.ocr_settings(a)?;
        let folder = self.resolve(a.str("folder")?, true)?;
        // A path that leaves the read root refuses the whole call before any work starts;
        // a file that is merely missing stays a per-file error below.
        let paths = a.strs("paths")?;
        for p in &paths {
            self.resolve_for(p, crate::file_access::Access::Read, true)?;
        }
        // Two inputs of one file name (from different folders) would write the same output:
        // the second would replace the first while both report success. The whole batch is
        // refused up front — before the folder is created, anything is read or the engines
        // load — naming the file, the way the default filesystem compares names.
        let targets: Vec<std::path::PathBuf> = paths.iter().map(|p| child(&folder, &input_file_name(p))).collect();
        let shared = shared_file_names(&targets);
        if !shared.is_empty() {
            return Err(ToolError::InvalidArgs(format!(
                "several paths share a file name, so their outputs in folder would overwrite each other (rename or run them separately): {}",
                shared.join(", ")
            )));
        }
        std::fs::create_dir_all(&folder).map_err(|e| failed(e.to_string()))?;
        let names: Vec<String> = paths.iter().map(|p| input_file_name(p)).collect();
        // Collision pre-flight: a searchable copy never silently overwrites. Every target is
        // checked before the first page is read; a collision aborts the whole batch with the
        // names in the error.
        let mut collisions = std::collections::BTreeSet::new();
        for name in names {
            if child(&folder, &name).exists() {
                collisions.insert(name);
            }
        }
        if !collisions.is_empty() {
            let mut list: Vec<String> = collisions.iter().take(5).cloned().collect();
            if collisions.len() > list.len() {
                list.push(format!("and {} more", collisions.len() - list.len()));
            }
            return Err(failed(format!(
                "the output folder already holds {} (delete or move them, or choose another folder): {}",
                if collisions.len() == 1 { "a file of that name" } else { "files of those names" },
                list.join(", ")
            )));
        }
        // The engines are built (and named if they cannot be) before the first file is read.
        let recognizers = pdfcraft_engine::ocr::recognizers().map_err(failed)?;
        // Each file opens in its own session; it keeps this one's JavaScript preference.
        let javascript = self.session.javascript();
        let mut out = Vec::new();
        let (mut ok, mut skipped_files, mut words) = (0usize, 0usize, 0usize);
        for p in paths {
            let name = input_file_name(p);
            let result =
                self.resolve(p, false).map_err(|e| e.to_string()).and_then(|src| crate::read_input_bytes(&src).map_err(|e| e.to_string())).and_then(
                    |bytes| {
                        pdfcraft_engine::ocr::recognize_file(
                            &name,
                            std::sync::Arc::new(bytes),
                            None,
                            settings.clone(),
                            &recognizers,
                            javascript,
                            |_, _| true,
                        )
                    },
                );
            match result {
                Ok(r) => {
                    let skipped_pages: Vec<usize> = r.pages.iter().filter(|p| p.skipped.is_some()).map(|p| p.page + 1).collect();
                    if r.skipped() {
                        // A file passed over by the skip-files option is its own bucket: its
                        // original is left alone and nothing is written.
                        skipped_files += 1;
                        out.push(json!({ "path": p, "skipped": r.file_skipped, "skipped_pages": skipped_pages }));
                        continue;
                    }
                    let target = child(&folder, &name);
                    write_atomic(&target, &r.bytes)?;
                    ok += 1;
                    words += r.words();
                    let mut entry = json!({ "path": p, "output": target.to_string_lossy(), "words": r.words(), "skipped_pages": skipped_pages });
                    // The batch's low-confidence note: at or under the settings' threshold (60
                    // by default), on 1-based sorted pages.
                    let threshold = settings.low_confidence_threshold;
                    if let Some((count, pages)) = pdfcraft_engine::ocr::low_confidence_pages(&r.pages, threshold) {
                        entry["low_confidence"] = json!({ "count": count, "pages": pages, "threshold": threshold });
                    }
                    out.push(entry);
                }
                Err(e) => out.push(json!({ "path": p, "error": e })),
            }
        }
        Ok(json!({ "files": out, "recognized": ok, "words": words, "skipped_files": skipped_files }))
    }

    pub(crate) fn ocr_recognize(&mut self, a: &Args) -> Result<Value> {
        use pdfcraft_engine::ocr::OutputMode;
        let mut settings = self.ocr_settings(a)?;
        let pages = if a.opt_ints("pages")?.is_some() { self.pages(a, "pages")? } else { Vec::new() };
        // Recognizing needs only permission to change the document; the words it found are
        // returned only when copying is allowed too.
        let (id, copy) = {
            let doc = self.doc(a)?;
            (doc.id, doc.allows_copying())
        };
        // The optional region reads exactly one page.
        if a.get("region").is_some() {
            if pages.len() != 1 {
                return Err(ToolError::InvalidArgs("region reads one page: name it in pages".into()));
            }
            settings.region = self.ocr_region(a, id, pages[0], &settings)?;
        }
        // The editable output's destination is checked before anything runs: a NEW file, never
        // the open source and never an existing file replaced silently.
        let out = match settings.output_mode {
            OutputMode::Searchable => {
                // `out` belongs to the editable output; a searchable run writes into the open
                // document, so an `out` here would be silently ignored (and never checked
                // against the root).
                if a.get("out").is_some() {
                    return Err(ToolError::InvalidArgs("out is only used with output_mode editable; remove it, or choose editable".into()));
                }
                None
            }
            OutputMode::EditableText => {
                // The editable output writes the recognized text out of the document: a
                // document that forbids copying refuses here, before anything runs.
                self.doc_to_copy(a)?;
                // A write: the file does not exist yet, and write_atomic makes its folder.
                let out = self.resolve(a.str("out")?, true)?;
                if let Some(source) = self.session.get(id).and_then(|d| d.path.clone())
                    && let (Ok(a), Ok(b)) = (std::fs::canonicalize(&out), std::fs::canonicalize(&source))
                    && a == b
                {
                    return Err(failed("out is the source document; the editable output is a new file, so choose another path"));
                }
                if out.exists() {
                    return Err(failed(format!(
                        "out already exists ({}); the editable output is a new file, so choose a path that does not exist yet",
                        out.to_string_lossy()
                    )));
                }
                Some(out)
            }
        };
        // Honest up front: the engines are built (and named if they cannot be) before anything
        // is read or written.
        let recognizers = pdfcraft_engine::ocr::recognizers().map_err(failed)?;
        match out {
            None => {
                let (found, out) = self.session.with_own_js_output(id, |s| s.recognize_text(id, &pages, settings)).map_err(failed)?;
                let warnings = out.errors;
                let words = found.iter().map(|p| p.words.len()).sum::<usize>();
                Ok(with_warnings(json!({ "words": words, "pages": Self::ocr_pages_json(&found, copy) }), warnings))
            }
            Some(out) => {
                let job = self.session.ocr_job(id, &pages, settings).ok_or_else(|| failed("the document could not be read"))?;
                let found = job.run(&recognizers, |_, _| true);
                let bytes = self.session.editable_ocr_bytes(id, &found).map_err(failed)?;
                // recognition can take minutes: a file created meanwhile is refused, not replaced
                if let Some(folder) = out.parent() {
                    std::fs::create_dir_all(folder).map_err(failed)?;
                }
                crate::paths::publish_new(&out, &bytes)?;
                Ok(json!({
                    "out": out.to_string_lossy(),
                    "words": found.iter().map(|p| p.words.len()).sum::<usize>(),
                    "pages": Self::ocr_pages_json(&found, copy),
                }))
            }
        }
    }

    pub(crate) fn ocr_status(&self) -> Result<Value> {
        use pdfcraft_engine::ocr;
        let dirs: Vec<String> = ocr::Models::search_dirs().iter().map(|d| d.to_string_lossy().into_owned()).collect();
        let langs: Vec<Value> = ocr::LANGUAGES.iter().map(|(c, n)| json!({ "code": c, "name": n })).collect();
        let engines: Vec<Value> = ocr::engines_status()
            .iter()
            .map(|e| {
                let mut v = json!({ "id": e.id, "available": e.available });
                if let Some(why) = &e.why_not {
                    v["unavailable"] = json!(why);
                }
                v
            })
            .collect();
        Ok(json!({ "available": ocr::available(), "search_dirs": dirs, "languages": langs, "engines": engines }))
    }
}

/// The file name an input is written under: its own file name, or `document.pdf` when it has none.
fn input_file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "document.pdf".into())
}

/// The output file names that two or more of `targets` share, each spelling listed once, in input
/// order. Names are compared without regard to case on Windows and macOS and exactly elsewhere; on
/// Windows a trailing dot or space is not part of the name (`scan.pdf.` is `scan.pdf`). Unicode
/// normalization forms (NFC and NFD spellings of one name) are not compared, so such inputs are
/// not caught. The folder is the same for every target, so only the names are compared.
fn shared_file_names(targets: &[std::path::PathBuf]) -> Vec<String> {
    let mut groups: std::collections::BTreeMap<String, (usize, Vec<String>)> = std::collections::BTreeMap::new();
    for target in targets {
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let key = if cfg!(windows) {
            name.trim_end_matches(['.', ' ']).to_lowercase()
        } else if cfg!(target_os = "macos") {
            // Case only; NFC and NFD spellings of one name stay distinct here (a known limit).
            name.to_lowercase()
        } else {
            name.clone()
        };
        let (count, spellings) = groups.entry(key).or_insert_with(|| (0, Vec::new()));
        *count += 1;
        if !spellings.contains(&name) {
            spellings.push(name);
        }
    }
    groups.into_values().filter(|(count, _)| *count > 1).flat_map(|(_, spellings)| spellings).collect()
}

#[cfg(test)]
mod shared_output_name_tests {
    use super::*;

    #[test]
    fn shared_output_names_follow_the_default_filesystem() {
        let targets = |names: &[&str]| -> Vec<std::path::PathBuf> { names.iter().map(|n| std::path::Path::new("out").join(n)).collect() };
        // A spelling that repeats is one shared name, listed once.
        assert_eq!(shared_file_names(&targets(&["a.pdf", "b.pdf", "a.pdf"])), vec!["a.pdf".to_string()]);
        assert!(shared_file_names(&targets(&["a.pdf", "b.pdf"])).is_empty());
        // Case is ignored on Windows and macOS only; a trailing dot is ignored on Windows only.
        let case = shared_file_names(&targets(&["scan.pdf", "Scan.PDF"]));
        let dot = shared_file_names(&targets(&["scan.pdf", "scan.pdf."]));
        assert_eq!(case.len(), if cfg!(any(windows, target_os = "macos")) { 2 } else { 0 }, "{case:?}");
        assert_eq!(dot.len(), if cfg!(windows) { 2 } else { 0 }, "{dot:?}");
    }
}
