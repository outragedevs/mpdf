use super::*;

/// Skips a test that needs the embedded catalogs when none were embedded (`CRAFT_I18N_DIR`
/// unset): the interface is then English only.
macro_rules! needs_catalogs {
    () => {
        if !needs_catalogs() {
            return;
        }
    };
}

/// The rows of `text` (catalog format) as (context, English source, translation), escapes
/// undone; comments, blank and malformed lines left out.
fn rows(text: &str) -> Vec<(String, String, String)> {
    let unescape = |s: &str| s.replace("\\\\", "\u{0}").replace("\\n", "\n").replace("\\t", "\t").replace('\u{0}', "\\");
    text.lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut c = l.split('\t');
            let (Some(context), Some(source), Some(translation), None) = (c.next(), c.next(), c.next(), c.next()) else { return None };
            Some((unescape(context), unescape(source), unescape(translation)))
        })
        .collect()
}

/// The embedded PdfCraft catalog of `code` (not the shared one), `""` without one.
fn app_catalog(code: &str) -> &'static str {
    CRAFT_I18N.iter().find(|(c, ..)| *c == code).map_or("", |(_, _, app)| *app)
}

#[test]
fn the_macos_bundle_declares_every_interface_language() {
    // AppKit translates its own dialogs (open and save panels) only into the languages the app
    // bundle declares, so `CFBundleLocalizations` must list every entry of `LANGUAGES`.
    let plist = include_str!("../../../../packaging/macos/Info.plist.in");
    let block = plist.split("<key>CFBundleLocalizations</key>").nth(1).expect("the template declares CFBundleLocalizations");
    let block = block.split("</array>").next().expect("the declaration is an array");
    let declared: Vec<String> = block.split("<string>").skip(1).filter_map(|s| s.split("</string>").next()).map(str::to_lowercase).collect();
    let registered: Vec<String> = LANGUAGES.iter().map(|l| l.code.to_lowercase()).collect();
    assert_eq!(declared, registered, "packaging/macos/Info.plist.in and LANGUAGES list different languages");
}

#[test]
fn keyboard_key_names_have_a_separate_context_and_english_fallback() {
    let keys = fixture_lang("x-keys", "key\tDelete\tEntf\n\tDelete\tLöschen\n\tOpen\tÖffnen\n");
    let previous = current();
    set_current(keys);
    assert_eq!(key_name("Delete"), "Entf");
    assert_eq!(t("Delete"), "Löschen");
    assert_eq!(key_name("Open"), "Open", "a missing key name must not borrow a command translation");
    set_current(Lang::EN);
    assert_eq!(key_name("Delete"), "Delete");
    set_current(previous);
}

/// Regression test: a language picker uses its native name only when a face can draw it, otherwise its
/// English name.
#[test]
fn picker_names_fall_back_to_english_when_their_script_has_no_face() {
    assert_eq!(Lang::EN.picker_name(|_| false), "English");
    needs_catalogs!();
    for language in Lang::all() {
        assert_eq!(language.picker_name(|_| true), language.name(), "the native name is kept when it can be drawn");
        assert!(!language.english_name().is_empty(), "{}", language.code());
        assert_ne!(language.english_name(), language.code(), "{} needs an English picker fallback", language.code());
    }
}

#[test]
fn tags_map_to_languages() {
    assert_eq!(lang_from_tag("en_US.UTF-8"), Some(Lang::EN));
    assert_eq!(lang_from_tag("C"), Some(Lang::EN));
    assert_eq!(lang_from_tag("POSIX"), Some(Lang::EN));
    assert_eq!(lang_from_tag(""), None);
    assert_eq!(lang_from_tag("_"), None);
    // Languages mPDF doesn't offer, also those PdfCraft did.
    assert_eq!(lang_from_tag("ja_JP.UTF-8"), None);
    assert_eq!(lang_from_tag("fr-BE"), None);
    needs_catalogs!();
    let (de, pl) = (Lang::from_code("de"), Lang::from_code("pl"));
    assert!(de.is_some() && pl.is_some());
    assert_eq!(lang_from_tag("de_DE.UTF-8"), de);
    assert_eq!(lang_from_tag("de-AT"), de);
    assert_eq!(lang_from_tag("pl_PL.UTF-8"), pl);
    assert_eq!(lang_from_tag("pl"), pl);
}

#[test]
fn candidates_walk_from_specific_to_general() {
    assert_eq!(candidates("de_AT.UTF-8"), ["de-at", "de"]);
    assert_eq!(candidates("pl-PL"), ["pl-pl", "pl"]);
    assert_eq!(candidates("zh-Hant-HK"), ["zh-hant-hk", "zh-hant", "zh"]);
    assert_eq!(candidates("de"), ["de"]);
    assert!(candidates("").is_empty());
}

/// The locale variables, the first detection step: `LC_ALL` over `LC_MESSAGES` over `LANG`, an
/// unsupported value passed over.
#[test]
fn locale_variables_pick_the_language_with_pdfcraft_mappings() {
    let env = |vars: &'static [(&'static str, &'static str)]| move |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
    assert_eq!(env_lang(env(&[])), None);
    assert_eq!(env_lang(env(&[("LANG", "en_US.UTF-8")])), Some(Lang::EN));
    assert_eq!(env_lang(env(&[("LANG", "ja_JP.UTF-8")])), None, "a language mPDF doesn't offer");
    needs_catalogs!();
    assert_eq!(env_lang(env(&[("LC_MESSAGES", "pl_PL.UTF-8"), ("LANG", "en_US.UTF-8")])), Lang::from_code("pl"));
    assert_eq!(env_lang(env(&[("LC_ALL", "fr_FR.UTF-8"), ("LANG", "de_DE.UTF-8")])), Lang::from_code("de"));
    // A neutral locale names no language: the next variable decides.
    assert_eq!(env_lang(env(&[("LC_ALL", "C"), ("LANG", "de_DE.UTF-8")])), Lang::from_code("de"));
}

/// A neutral locale (`C`, `POSIX`, `C.UTF-8`) names no language on any system, so the system's
/// own list decides, also when a removed language is migrated: not English by default.
#[test]
fn a_neutral_locale_leaves_the_language_to_the_system() {
    let env = |vars: &'static [(&'static str, &'static str)]| move |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
    for tag in ["C", "C.UTF-8", "POSIX", "posix.UTF-8", "  C.UTF-8  "] {
        assert_eq!(language_override(tag), None, "{tag}");
    }
    assert_eq!(env_lang(env(&[("LC_ALL", "C.UTF-8")])), None);
    assert_eq!(env_lang(env(&[("LC_ALL", "C"), ("LC_MESSAGES", "POSIX"), ("LANG", "C.UTF-8")])), None);
    needs_catalogs!();
    let pl = Lang::from_code("pl");
    // `detect_os_lang`'s order: the variables, then the system list.
    let os = || env_lang(env(&[("LC_ALL", "C")])).or_else(|| first_supported("(\n    \"pl-PL\",\n    \"en-US\"\n)\n"));
    assert_eq!(os(), pl);
    assert_eq!(migrate_removed("ja", os), pl.map(Lang::code), "migrated to the system's language");
}

/// The macOS preferred-languages list (`defaults read -g AppleLanguages`), the second step: the
/// first language mPDF offers wins.
#[test]
fn macos_language_list_is_parsed() {
    assert_eq!(first_supported("("), None);
    assert_eq!(first_supported("(\n    \"ja-JP\",\n    \"en-US\"\n)\n"), Some(Lang::EN));
    needs_catalogs!();
    assert_eq!(first_supported("(\n    \"de-DE\",\n    \"en-US\"\n)\n"), Lang::from_code("de"));
    assert_eq!(first_supported("(\n    \"fr-FR\",\n    \"pl-PL\"\n)\n"), Lang::from_code("pl"));
}

/// The Windows display languages (`sys_locale`), the last step: one tag per line.
#[test]
fn windows_display_language_resolves_chinese_scripts() {
    assert_eq!(first_supported("\r\n"), None);
    assert_eq!(first_supported("zh-CN\r\n"), None, "a language mPDF doesn't offer");
    assert_eq!(first_supported("en-US\r\n"), Some(Lang::EN));
    needs_catalogs!();
    assert_eq!(first_supported("de-DE\r\n"), Lang::from_code("de"));
    assert_eq!(first_supported("fr-FR\r\npl-PL\r\nen-US\r\n"), Lang::from_code("pl"));
}

#[test]
fn neutral_locale_does_not_override_display_language() {
    needs_catalogs!();
    let de = Lang::from_code("de").unwrap();
    for tag in ["C", "C.UTF-8", "POSIX", "posix.UTF-8", "", "  C.UTF-8  ", "unsupported"] {
        assert_eq!(language_override(tag), None, "{tag}");
        assert_eq!(language_override(tag).or_else(|| first_supported("unsupported-XY\nde-DE\nen-US")), Some(de));
    }
    assert_eq!(["C.UTF-8", "POSIX", "de_DE.UTF-8"].into_iter().find_map(language_override), Some(de));
    assert_eq!(language_override("de_DE.UTF-8"), Some(de));
    assert_eq!(language_override("en_US.UTF-8"), Some(Lang::EN));
    assert_eq!(language_override("pl_PL.UTF-8"), Lang::from_code("pl"));
}

#[cfg(target_os = "windows")]
#[test]
fn windows_display_language_query_returns_a_locale_tag() {
    // One tag per line, as `first_supported` reads them: a machine with several display
    // languages reports them all, so each line is checked rather than the list as a whole.
    let list = windows_ui_language().expect("Windows should report a display language");
    let tags: Vec<&str> = list.lines().map(str::trim).filter(|t| !t.is_empty()).collect();
    assert!(!tags.is_empty(), "no display language in {list:?}");
    for tag in tags {
        assert!(tag.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric())), "not a locale tag: {tag:?}");
    }
}

#[test]
fn preferences_resolve_with_fallback() {
    assert_eq!(Lang::from_pref("en"), Lang::EN);
    // `auto` and unknown codes follow the system (English under test).
    assert_eq!(Lang::from_pref(AUTO), Lang::EN);
    assert_eq!(Lang::from_pref("xx-unknown"), Lang::EN);
    // A settings file from PdfCraft or an earlier mPDF can name a language mPDF no longer offers:
    // it follows the system too, and is not a value the preference takes.
    assert_eq!(Lang::from_pref("ja"), Lang::EN);
    assert_eq!(normalize_pref("ja"), None);
    assert_eq!(normalize_pref("Auto"), Some(AUTO));
    assert_eq!(normalize_pref("xx"), None);
    needs_catalogs!();
    let de = Lang::from_code("de").expect("de registered");
    assert_eq!(Lang::from_pref("de"), de);
    assert_eq!(Lang::from_pref("DE"), de);
    assert_eq!(normalize_pref("PL"), Some("pl"));
}

/// PdfCraft offers exactly the languages in `LANGUAGES` when craft-i18n is embedded, and English
/// alone when it isn't: a missing catalog never fails, it shows English.
#[test]
fn the_languages_offered_are_the_embedded_ones_of_the_list() {
    let all: Vec<&str> = Lang::all().map(Lang::code).collect();
    if !catalogs_embedded() {
        assert_eq!(all, ["en"]);
        assert_eq!(Lang::from_code("fr"), None);
        assert_eq!(Lang::from_pref("fr"), Lang::EN, "a saved language without a catalog shows English");
        assert_eq!(normalize_pref("fr"), None);
        assert_eq!(tr(Lang::EN, "File"), "File");
        return;
    }
    let listed: Vec<&str> = LANGUAGES.iter().map(|l| l.code).collect();
    assert_eq!(all, listed, "every language PdfCraft lists has its catalog in craft-i18n");
    assert!(Lang::from_code("pseudo").is_none(), "the pseudo locale is never a setting");
    // craft-i18n has catalogs PdfCraft doesn't offer (yet); they are never offered here.
    for code in CRAFT_I18N.iter().map(|(c, ..)| *c).filter(|c| !listed.contains(c)) {
        assert_eq!(Lang::from_code(code), None, "{code} is not one of PdfCraft's languages");
    }
}

#[test]
fn lookups_fall_back_to_english() {
    assert_eq!(tr(Lang::EN, "File"), "File");
    assert!(!has(Lang::EN, "Save"));
    needs_catalogs!();
    let de = Lang::from_code("de").expect("de registered");
    assert_eq!(tr(de, "no such label"), "no such label");
    assert_eq!(tr(de, "Bericht des Nutzers.pdf"), "Bericht des Nutzers.pdf");
    assert_eq!(tr_id(de, "no.such.id", "no such label"), "no such label");
    assert_eq!(tr_ctx(de, "no such context", "no such label"), "no such label");
}

#[test]
fn catalog_kinds_are_parsed_and_looked_up() {
    let l = fixture_lang(
        "ja",
        "# c\n\tHello\tこんにちは\n@id\tfile.save\t保存する\nmenu\tWindows\tウィンドウ群\n@plural\t{n} file|{n} files\t{n} 個\n\n",
    );
    assert!(l.i18n().check_all().is_empty(), "{:?}", l.i18n().check_all());
    assert_eq!(tr(l, "Hello"), "こんにちは");
    assert_eq!(tr_id(l, "file.save", "Save"), "保存する");
    assert_eq!(tr_ctx(l, "menu", "Windows"), "ウィンドウ群");
    assert_eq!(tr_ctx(l, "other", "Windows"), "Windows");
    assert_eq!(trn(l, 0, "{n} file", "{n} files"), "0 個");
    assert_eq!(trn(l, 5, "{n} file", "{n} files"), "5 個");
}

/// A bad line is skipped and reported; the rest of the catalog still loads.
#[test]
fn malformed_lines_are_reported_not_fatal() {
    let l = fixture_lang("x-bad", "\tok\tはい\nno tabs here\n\tonly\n\ta\tb\tc\textra\n\t\tempty source\n\tOpen…\tOpen\n");
    assert_eq!(tr(l, "ok"), "はい");
    assert_eq!(tr(l, "Open…"), "Open…", "a row that drops the ellipsis is skipped");
    assert_eq!(l.i18n().check_all().len(), 5, "{:?}", l.i18n().check_all());
}

#[test]
fn catalogs_handle_escapes_crlf_and_distinct_contexts() {
    let l =
        fixture_lang("x-esc", "# comment\r\n\r\n\tLine\\nTab\\tPath\\\\\tOther\\nTab\\tPath\\\\\r\nweight\tLight\tThin\r\ntheme\tLight\tPale\r\n");
    assert!(l.i18n().check_all().is_empty(), "{:?}", l.i18n().check_all());
    assert_eq!(tr(l, "Line\nTab\tPath\\"), "Other\nTab\tPath\\");
    assert_eq!(tr_ctx(l, "weight", "Light"), "Thin");
    assert_eq!(tr_ctx(l, "theme", "Light"), "Pale");
}

#[test]
fn broken_catalog_falls_back_to_english() {
    let broken = fixture_lang("x-broken", "malformed\n\\");
    assert_eq!(tr(broken, "File"), "File");
    assert_eq!(trn(broken, 2, "{n} page", "{n} pages"), "2 pages");
}

#[test]
fn contextual_id_and_plural_lookups_have_english_fallbacks() {
    let l = fixture_lang(
        "de",
        "\tLight\tPlain light\nweight\tLight\tThin\n@id\tfile.open\tOpen dialog…\n@plural\t{n} page|{n} pages\tOne page: {n}|Many pages: {n}\n",
    );
    assert_eq!(tr_ctx(l, "weight", "Light"), "Thin");
    assert_eq!(tr_ctx(l, "theme", "Light"), "Plain light");
    assert_eq!(tr_ctx(l, "theme", "Unknown"), "Unknown");
    assert_eq!(tr_id(l, "file.open", "Reworded English…"), "Open dialog…");
    assert_eq!(tr_id(l, "unknown", "Light"), "Plain light");
    assert_eq!(tr_id(l, "unknown", "Unknown"), "Unknown");
    assert_eq!(trn(l, 1, "{n} page", "{n} pages"), "One page: 1");
    assert_eq!(trn(l, 0, "{n} page", "{n} pages"), "Many pages: 0");
    assert_eq!(trn(l, 1234, "{n} page", "{n} pages"), "Many pages: 1234", "no grouping, as before");
    assert_eq!(trn(l, u64::MAX, "{n} page", "{n} pages"), format!("Many pages: {}", u64::MAX));
}

#[test]
fn formatting_reorders_parameters_without_reinterpreting_user_text() {
    let args = [("file", "日本語-{n}.pdf"), ("n", "2")];
    assert_eq!(fmt("{n}: {file}; {unknown}", &args), "2: 日本語-{n}.pdf; {unknown}");
    assert_eq!(fmt("{file} / {file}", &args), "日本語-{n}.pdf / 日本語-{n}.pdf");
    assert_eq!(fmt("text {unfinished", &args), "text {unfinished");
    assert_eq!(fmt("}{n}{", &args), "}2{");
    assert_eq!(fmt("unchanged", &[]), "unchanged");
}

/// The UI source files (the `i18n` folder aside), each without its test modules.
fn ui_sources() -> Vec<String> {
    let mut stack = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut sources = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).expect("UI source directory") {
            let path = entry.expect("UI source entry").path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "i18n") {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = std::fs::read_to_string(&path).expect("UI source file").replace("\r\n", "\n");
                sources.push(without_test_modules(&source).unwrap_or_else(|| panic!("{}: an unclosed test module", path.display())));
            }
        }
    }
    sources
}

/// `source` without its `#[cfg(test)]` modules: an inline module's block is cut out, braces
/// matched past strings, characters and comments, and a declaration (`mod tests;`) alone; the code
/// after either is kept. `None` when a module's block never closes.
/// The length of the block comment `s` starts with (`/*`), nested ones counted as Rust counts
/// them; `None` when it never closes.
fn block_comment_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let (mut depth, mut i) = (0usize, 0usize);
    while i + 1 < bytes.len() {
        match (bytes[i], bytes[i + 1]) {
            (b'/', b'*') => {
                depth += 1;
                i += 2;
            }
            (b'*', b'/') => {
                depth = depth.checked_sub(1)?;
                i += 2;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn without_test_modules(source: &str) -> Option<String> {
    const ATTRIBUTE: &str = "#[cfg(test)]";
    let mut kept = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(at) = rest.find(ATTRIBUTE) {
        let after = &rest[at + ATTRIBUTE.len()..];
        let item = after.trim_start();
        let item = item.strip_prefix("pub(crate) ").or_else(|| item.strip_prefix("pub ")).unwrap_or(item);
        if !item.starts_with("mod ") {
            kept.push_str(&rest[..at + ATTRIBUTE.len()]);
            rest = after;
            continue;
        }
        kept.push_str(&rest[..at]);
        let open = item.find(['{', ';'])?;
        rest = if item[open..].starts_with(';') { &item[open + 1..] } else { &item[open + block_len(&item[open..])?..] };
    }
    kept.push_str(rest);
    Some(kept)
}

/// The length of the block `code` starts with (at its `{`), through its matching `}`, skipping
/// strings, raw strings, character literals and comments. `None` when it never closes.
fn block_len(code: &str) -> Option<usize> {
    let bytes = code.as_bytes();
    let (mut i, mut depth) = (0, 0usize);
    while i < bytes.len() {
        if !code.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let rest = &code[i..];
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b'/' if rest.starts_with("//") => i += rest.find('\n').unwrap_or(rest.len()) - 1,
            // Rust block comments nest: `/* a /* b */ } */` ends at the second `*/`.
            b'/' if rest.starts_with("/*") => i += block_comment_len(rest)? - 1,
            b'r' if rest.starts_with("r\"") || rest.starts_with("r#") => {
                let hashes = rest[1..].bytes().take_while(|b| *b == b'#').count();
                if rest[1 + hashes..].starts_with('"') {
                    let close = format!("\"{}", "#".repeat(hashes));
                    i += 2 + hashes + rest[2 + hashes..].find(&close)? + close.len() - 1;
                }
            }
            b'"' => {
                let mut escaped = false;
                let end = rest[1..].char_indices().find_map(|(j, c)| {
                    let closes = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    closes.then_some(j)
                })?;
                i += end + 1;
            }
            // A character literal ('{', '\''), not a lifetime ('a).
            b'\'' if rest[1..].starts_with('\\') => i += 3 + rest.get(3..)?.find('\'')?,
            b'\'' => {
                if let Some(c) = rest[1..].chars().next()
                    && rest[1 + c.len_utf8()..].starts_with('\'')
                {
                    i += c.len_utf8() + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Every literal passed to `tl!(…)`, `crate::i18n::t(…)`, `notify_tr(…)` or `notify_fmt(…)` in
/// `source`, unescaped, including literals on a line of their own.
fn literals_in(source: &str) -> std::collections::BTreeSet<String> {
    let mut literals = std::collections::BTreeSet::new();
    // `notify_tr` and `notify_fmt` translate the literal they are given; a template's values
    // follow it, so any argument may come after its literal.
    let source = source.replace("crate::i18n::t(", "tl!(").replace(".notify_tr(", "tl!(").replace(".notify_fmt(", "tl!(\u{1}");
    let mut rest = source.as_str();
    while let Some((_, after)) = rest.split_once("tl!(") {
        let (after, templated) = match after.strip_prefix('\u{1}') {
            Some(after) => (after, true),
            None => (after, false),
        };
        let after = after.trim_start();
        let Some(after) = after.strip_prefix('"') else {
            rest = after;
            continue;
        };
        let mut escaped = false;
        let end = after
            .char_indices()
            .find_map(|(i, c)| {
                if c == '"' && !escaped {
                    return Some(i);
                }
                escaped = c == '\\' && !escaped;
                None
            })
            .expect("closed tl! literal");
        let (raw, tail) = after.split_at(end);
        let argument_end = tail.strip_prefix('"').expect("closing quote").trim_start();
        let literal_call =
            argument_end.starts_with(')') || argument_end.strip_prefix(',').is_some_and(|rest| templated || rest.trim_start().starts_with(')'));
        if literal_call {
            let label: String = serde_json::from_str(&format!("\"{raw}\"")).expect("UI literal escapes");
            literals.insert(label);
        }
        rest = tail.strip_prefix('"').expect("closing quote");
    }
    literals
}

/// [`literals_in`] the whole UI source, test modules aside.
fn ui_literals() -> std::collections::BTreeSet<String> {
    ui_sources().iter().flat_map(|source| literals_in(source)).collect()
}

/// A test module declared at the top of a file hides nothing after it from the scans, and an
/// inline one hides only its own block, braces in its strings and characters included.
#[test]
fn the_scans_skip_test_modules_and_nothing_else() {
    let source = "#[cfg(test)]\nmod loose_tests;\n#[cfg(test)]\npub(crate) mod more_tests;\n#[cfg(test)]\nuse helper::x;\n\
        fn shown() { app.notify_tr(\"An untranslated sentence after a test declaration\"); }\n\
        #[cfg(test)]\nmod tests {\n    fn t() { let _ = ('{', \"}}\", r#\"{\"#, '\\''); tl!(\"Only in a test\"); }\n    // }\n    /* } */\n    /* outer /* inner */ } still a comment */\n    fn u() { tl!(\"Also only in a test\"); }\n}\n\
        fn after() { let n = trn(lang, 2, \"{n} after\", \"{n} afters\"); tl!(\"After the test module\"); }\n";
    let kept = without_test_modules(source).expect("closed");
    assert!(kept.contains("#[cfg(test)]\nuse helper::x;"), "an attribute on anything else stays: {kept}");
    let literals = literals_in(&kept);
    assert!(literals.contains("An untranslated sentence after a test declaration"), "{literals:?}");
    assert!(literals.contains("After the test module"), "{literals:?}");
    assert!(!literals.contains("Only in a test"), "{literals:?}");
    assert!(!literals.contains("Also only in a test"), "a nested block comment hides nothing: {literals:?}");
    assert!(plurals_in(&kept).contains(&("{n} after".to_owned(), "{n} afters".to_owned())));
    // A parenthesis in a character literal isn't a delimiter, a call in a comment isn't one, and
    // Rust escapes decode as Rust's.
    let calls = plurals_in(
        "let a = trn(lang, text.matches('(').count() as u64, \"{n} bracket\", \"{n} brackets\");\n\
         // trn(lang, n, \"{n} example\", \"{n} examples\")\n\
         let b = trn(lang, n, \"{n} dot\\u{2026}\", \"{n} dots\\u{2026}\");",
    );
    assert!(calls.contains(&("{n} bracket".to_owned(), "{n} brackets".to_owned())), "{calls:?}");
    assert!(calls.contains(&("{n} dot\u{2026}".to_owned(), "{n} dots\u{2026}".to_owned())), "{calls:?}");
    assert!(!calls.iter().any(|(one, _)| one == "{n} example"), "{calls:?}");
    assert_eq!(without_test_modules("#[cfg(test)]\nmod tests { fn open() {"), None);
    assert_eq!(block_comment_len("/* a /* b */ } */ x"), Some(17));
    assert_eq!(block_comment_len("/* a /* b */ }"), None);
    if catalogs_embedded() {
        let de = Lang::from_code("de").expect("de registered");
        let missing = literals.iter().filter(|s| tr(de, s) == s.as_str()).count();
        assert_eq!(missing, 2, "the sentences after the test modules are caught as untranslated");
    }
}

/// Each translated label of a visible signature that runs into its value keeps a separator
/// at its end.
#[test]
fn signature_appearance_labels_keep_their_separator() {
    needs_catalogs!();
    let english = pdfcraft_engine::sign::AppearanceLabels::default();
    for lang in Lang::all().filter(|l| *l != Lang::EN) {
        for (field, label) in english.fields() {
            let said = tr(lang, label);
            if field != "signed_by" && !lang.rtl() {
                assert!(said.ends_with(' ') || said.ends_with('：'), "{}: the {field} label runs into its value: {said:?}", lang.code());
            }
        }
    }
}

#[test]
fn history_labels_keep_captured_names() {
    set_current(Lang::EN);
    assert_eq!(command_label("Undo Fill in Save {e}"), "Undo Fill in Save {e}");
    assert_eq!(action_label("Untranslated custom action"), "Untranslated custom action");
}

/// An `@id` row that drops the English label's trailing `…` or changes its `{placeholders}` is not
/// used, by the menus or by `tr_id`: the label's translation shows instead. craft-i18n checks
/// neither for `@id` rows, whose source is the command id.
#[test]
fn an_id_row_that_changes_the_label_s_shape_is_not_used() {
    let l = fixture_lang(
        "x-shape",
        "@id\tfile.open\tÖffnen\n@id\tfile.close\tSchließen {name}\n@id\tfile.save\tSichern…\n\tOpen…\tÖffnen…\n\tClose\tSchließen\n",
    );
    assert_eq!(tr_id(l, "file.open", "Open…"), "Öffnen…", "the row drops the ellipsis");
    assert_eq!(tr_id(l, "file.close", "Close"), "Schließen", "the row adds a placeholder");
    assert_eq!(tr_id(l, "file.save", "Save…"), "Sichern…", "a row that keeps the shape is used");
    set_current(l);
    assert_eq!(menu_label("file.open", "Open…"), "Öffnen…");
    assert_eq!(menu_label("file.close", "Close"), "Schließen");
    assert_eq!(menu_label("file.save", "Save…"), "Sichern…");
    set_current(Lang::EN);
    assert!(same_shape("{b} und {a}", "{a} and {b}"), "placeholders may be reordered");
    assert!(!same_shape("Öffnen {name…", "Open…"), "a placeholder left open");
    assert!(!same_shape("Öffnen name}…", "Open…"), "a closing brace without its opening one");
    assert!(!same_shape("{name}} öffnen", "Open {name}"), "a second closing brace");
}

/// Command ids go by PdfCraft's own `@id` rows only: the shared catalog's are keyed by the other
/// apps' command ids (in Bulgarian its `file.close` row is the id itself). The Undo/Redo phrases
/// are used only as a pair: a shared "Undo {action}" comes without its "Redo {action}".
#[test]
fn command_ids_and_undo_phrases_come_from_pdfcraft_s_own_rows() {
    let fx = fixture_lang(
        "x-own",
        "@id\tfile.close\tClose-FX\n\tUndo {action}\tFX-undo: {action}\n\tClose file\tClose file-FX\n\tUndo\tFX-U\n\tRedo\tFX-R\n",
    );
    assert_eq!(tr_id(fx, "file.close", "Close file"), "Close-FX", "a row of its own is used");
    set_current(fx);
    assert_eq!(menu_label("file.close", "Close file"), "Close-FX");
    assert_eq!(command_label("Undo Something"), "FX-U Something", "one phrase without its pair is not used");
    let pair = fixture_lang("x-pair", "\tUndo {action}\tFX-undo: {action}\n\tRedo {action}\tFX-redo: {action}\n");
    set_current(pair);
    assert_eq!(command_label("Undo Something"), "FX-undo: Something");
    assert_eq!(command_label("Redo Something"), "FX-redo: Something");
    set_current(Lang::EN);
    needs_catalogs!();
    for code in ["de", "pl"] {
        let lang = Lang::from_code(code).expect("registered");
        if lang.has_own("@id", "file.close") {
            continue;
        }
        assert_eq!(tr_id(lang, "file.close", "Close file"), tr(lang, "Close file"), "{code}: file.close is not a shared row's");
        set_current(lang);
        assert_eq!(menu_label("file.close", "Close file"), command_label("Close file"), "{code}");
    }
    for code in ["de", "pl"] {
        let lang = Lang::from_code(code).expect("registered");
        if has(lang, "Redo {action}") {
            continue;
        }
        set_current(lang);
        assert_eq!(command_label("Undo Something"), format!("{} Something", t("Undo")), "{code}");
        assert_eq!(command_label("Redo Something"), format!("{} Something", t("Redo")), "{code}");
    }
    set_current(Lang::EN);
}

#[test]
fn current_language_is_per_thread() {
    set_current(fixture_lang("x-thread", "\tFile\tファイル\n"));
    assert_eq!(t("File"), "ファイル");
    std::thread::spawn(|| assert_eq!(current(), Lang::EN)).join().unwrap();
    set_current(Lang::EN);
    assert_eq!(t("File"), "File");
}

#[test]
fn plurals_and_placeholders() {
    assert_eq!(trn(Lang::EN, 1, "{n} item", "{n} items"), "1 item");
    assert_eq!(trn(Lang::EN, 0, "{n} item", "{n} items"), "0 items");
    assert_eq!(trn(Lang::EN, 7, "{n} item", "{n} items"), "7 items");
    assert_eq!(trn(Lang::EN, 12345, "{n} item", "{n} items"), "12345 items");
    assert_eq!(fmt("{b} before {a}", &[("a", "x"), ("b", "y"), ("c", "z")]), "y before x");
    assert_eq!(fmt("{missing}", &[]), "{missing}");
    needs_catalogs!();
    // No catalog has this `@plural` entry: German falls back to the English forms.
    assert_eq!(trn(Lang::from_code("de").expect("de registered"), 7, "{n} test item", "{n} test items"), "7 test items");
}

/// PdfCraft's plural rules before craft-i18n (form index by count), kept to show the crate's
/// CLDR categories pick the same form of the same rows.
fn pdfcraft_plural_rule(code: &str) -> fn(u64) -> usize {
    fn one_other(n: u64) -> usize {
        usize::from(n != 1)
    }
    fn pl(n: u64) -> usize {
        match (n, n % 100, n % 10) {
            (1, _, _) => 0,
            (_, 12..=14, _) => 2,
            (_, _, 2..=4) => 1,
            _ => 2,
        }
    }
    match code {
        "pl" => pl,
        _ => one_other,
    }
}

/// The counts the plural checks try: 0..=200, then large ones with every ending.
fn plural_counts() -> impl Iterator<Item = u64> {
    (0..=200).chain([1000, 1001, 1002, 1003, 1011, 1012, 1021, 1100, 1_000_000, 1_000_001, 2_000_000, 123_456_789, u64::MAX - 13, u64::MAX])
}

/// craft-i18n picks plural forms by CLDR category, PdfCraft by its own rules: for every language
/// the two choose the same form wherever they list as many forms.
#[test]
fn plural_forms_follow_the_rules_pdfcraft_had() {
    let mut split = Vec::new();
    // English has no catalog: its own two forms, `one` for 1 alone, as PdfCraft's rule had it.
    assert_eq!(plural_counts().map(|n| trn(Lang::EN, n, "1", "x")).filter(|s| s == "1").count(), 1);
    for info in LANGUAGES.iter().filter(|l| l.code != "en") {
        let rule = pdfcraft_plural_rule(info.code);
        let pdfcraft_forms = (0..=1000).map(rule).max().unwrap_or(0) + 1;
        // How many forms CLDR gives this language: the first form count whose row loads.
        let fixture = |forms: usize| {
            let row = (0..forms).map(|i| format!("F{i} {{n}}")).collect::<Vec<_>>().join("|");
            fixture_lang(info.code, Box::leak(format!("@plural\t{{n}} x|{{n}} xs\t{row}\n").into_boxed_str()))
        };
        let (forms, lang) =
            (1..=6).map(|f| (f, fixture(f))).find(|(_, l)| trn(*l, 5, "{n} x", "{n} xs").starts_with('F')).expect("a form count loads");
        if forms != pdfcraft_forms {
            split.push((info.code, pdfcraft_forms, forms));
            assert_eq!(pdfcraft_forms, 1, "{}: PdfCraft listed {pdfcraft_forms} forms, CLDR {forms}", info.code);
            continue;
        }
        for n in plural_counts() {
            assert_eq!(trn(lang, n, "{n} x", "{n} xs"), format!("F{} {n}", rule(n)), "{}: count {n}", info.code);
        }
    }
    let codes: Vec<&str> = split.iter().map(|(c, ..)| *c).collect();
    assert!(codes.is_empty(), "the languages CLDR gives more forms than PdfCraft had: {codes:?}");
    if !needs_catalogs() {
        return;
    }
    for (code, ..) in split {
        let lang = Lang::from_code(code).expect("registered");
        for (_, source, forms) in lang.catalog_texts().flat_map(rows).filter(|(c, ..)| c == "@plural") {
            let distinct: std::collections::BTreeSet<&str> = forms.split('|').collect();
            if distinct.len() > 1 {
                println!("{code}: {source:?} has forms that differ, so PdfCraft's single form is no longer the only text: {forms:?}");
            }
        }
    }
}

#[test]
fn language_persists_and_invalid_input_keeps_current_language() {
    let mut app = crate::PdfCraftApp::default();
    assert_eq!(app.language, AUTO);
    assert!(app.set_option("language", "xx").is_err());
    // Settings written before the system-locale default (no key) follow the system.
    let mut legacy = crate::PdfCraftApp::default();
    legacy.restore("{}");
    assert_eq!(legacy.language, AUTO);
    needs_catalogs!();
    app.set_option("language", "DE").unwrap();
    assert_eq!(app.language, "de");
    assert!(app.set_option("language", "xx").is_err());
    assert!(app.set_option("language", "ja").is_err(), "a language mPDF doesn't offer");
    assert_eq!(app.language, "de");
    let mut restored = crate::PdfCraftApp::default();
    restored.restore(&app.persist());
    assert_eq!(restored.language, "de");
    restored.restore(r#"{"language":"xx"}"#);
    assert_eq!(restored.language, "de");
    app.set_option("language", AUTO).unwrap();
    assert_eq!(app.language, AUTO);
}

#[test]
fn german_is_registered() {
    needs_catalogs!();
    let de = Lang::from_code("de").expect("de registered");
    assert_eq!(de.name(), "Deutsch");
    assert_eq!(normalize_pref("DE"), Some("de"));
    assert_eq!(lang_from_tag("de_DE.UTF-8"), Some(de));
    assert_eq!(lang_from_tag("de-AT"), Some(de));
    assert_eq!(lang_from_tag("de_CH"), Some(de));
    assert_eq!(first_supported("de-DE\r\nen-US"), Some(de));
    assert_eq!(tr(de, "Bericht des Nutzers.pdf"), "Bericht des Nutzers.pdf");
    let mut app = crate::PdfCraftApp::default();
    app.set_option("language", "de").unwrap();
    assert_eq!(app.language, "de");
    let mut restored = crate::PdfCraftApp::default();
    restored.restore(&app.persist());
    assert_eq!(restored.language, "de");
}

#[test]
fn tool_names_inside_sentences_are_lowercased_except_in_german() {
    set_current(Lang::EN);
    assert_eq!(in_sentence("Text Box"), "text box");
    needs_catalogs!();
    set_current(Lang::from_code("de").expect("de registered"));
    assert_eq!(in_sentence("Textfeld"), "Textfeld");
    set_current(Lang::EN);
}

/// The language list is well-formed. Problems in the embedded catalogs are not failed: craft-i18n
/// checks its rows, a row PdfCraft can't use shows in English, and `translation_gaps_report`
/// lists the `@id` rows PdfCraft doesn't use ([`unused_id_rows`]).
#[test]
fn bundled_catalogs_are_consistent() {
    let mut codes = std::collections::HashSet::new();
    for l in &LANGUAGES {
        assert!(codes.insert(l.code), "duplicate code {}", l.code);
        assert!(l.code == l.code.to_ascii_lowercase() && !l.code.is_empty(), "{}", l.code);
    }
    assert_eq!(LANGUAGES.first().map(|l| l.code), Some("en"), "English first: the source and the fallback");
    if !needs_catalogs() {
        return;
    }
    let problems = I18N.check_all();
    if !problems.is_empty() {
        println!("{} catalog rows are skipped (they show in English):\n{problems:#?}", problems.len());
    }
}

/// The `@id` rows of the embedded PdfCraft catalogs that are never shown, for the translation gaps
/// report: a row for a command PdfCraft doesn't have, and one that doesn't keep its label's
/// placeholders or trailing `…` ([`same_shape`]), whose label's translation shows instead. One
/// line each under a heading; empty when there are none.
fn unused_id_rows() -> String {
    let mut out = Vec::new();
    for lang in Lang::all().filter(|l| *l != Lang::EN) {
        for (_, id, translation) in rows(app_catalog(lang.code())).into_iter().filter(|(c, ..)| c == "@id") {
            if id == "language.name" {
                continue;
            }
            let Some(command) = pdfcraft_engine::commands::command(&id) else {
                out.push(format!("{}: @id {id:?} names a command PdfCraft doesn't have", lang.code()));
                continue;
            };
            if !same_shape(&translation, command.label) {
                let label = command.label;
                out.push(format!("{}: @id {id:?} doesn't keep the placeholders or ellipsis of {label:?}: {translation:?}", lang.code()));
            }
        }
    }
    if out.is_empty() {
        return String::new();
    }
    format!("{} @id rows not used (their label's translation shows):\n{}", out.len(), out.iter().map(|row| format!("  {row}\n")).collect::<String>())
}

/// The (context, English source) keys PdfCraft looks up: the UI source's literals, the commands,
/// All tools, the engine's own wordings, and every key of every embedded PdfCraft catalog (which
/// covers contextual, plural and dynamically looked-up strings the scan can't see).
fn english_keys() -> std::collections::BTreeSet<(String, String)> {
    use std::collections::BTreeSet;
    let mut plain: BTreeSet<String> = ui_literals();
    let mut add = |s: &str| {
        plain.insert(s.to_string());
    };
    for command in pdfcraft_engine::commands::COMMANDS {
        add(command.label);
        command.menu.into_iter().for_each(&mut add);
    }
    for group in pdfcraft_engine::catalog::TOOL_GROUPS {
        add(group.label);
        for section in group.sections {
            add(section.title);
            section.items.iter().for_each(|item| add(item.label));
        }
    }
    pdfcraft_engine::catalog::TOOL_CATEGORIES.iter().for_each(|category| add(category.label));
    let engine: [&[&str]; 9] = [
        pdfcraft_engine::a11y::WORDINGS,
        pdfcraft_engine::a11y::REPORT_WORDS,
        pdfcraft_engine::pdfa::WORDINGS,
        pdfcraft_engine::sign::pdf::WORDINGS,
        pdfcraft_engine::sign::pdf::kind::ALL,
        pdfcraft_engine::print::WORDINGS,
        pdfcraft_engine::EDIT_LABELS,
        pdfcraft_engine::BATCH_LABELS,
        pdfcraft_engine::field_table::WORDINGS,
    ];
    engine.into_iter().flatten().for_each(|s| add(s));
    pdfcraft_engine::sign::AppearanceLabels::default().fields().into_iter().for_each(|(_, label)| add(label));
    crate::credits::NameMode::ALL.iter().for_each(|mode| add(mode.label()));
    for key in crate::credits::SortKey::ALL {
        let (label, header) = key.label();
        add(label);
        add(header);
    }
    crate::credits::MODEL_COLUMNS.iter().for_each(|s| add(s));
    // (context, source) keys; `@id` rows only reword a command label, which is in `plain`.
    let mut keys: BTreeSet<(String, String)> = plain.into_iter().map(|s| (String::new(), s)).collect();
    for (_, _, app) in CRAFT_I18N {
        keys.extend(rows(app).into_iter().filter(|(context, ..)| context != "@id").map(|(context, source, _)| (context, source)));
    }
    keys
}

/// The translation gaps report (`cargo xtask i18n-report`, a step of `cargo xtask ci`): for
/// each language, how many English strings it has no translation for, and the first few, and how
/// many are kept in English (a row whose translation is the English itself). It never fails: a
/// missing string shows in English, and translators fill it in craft-i18n. Without embedded
/// catalogs it says so.
///
/// The English strings are the UI source's literals, the commands, All tools, the engine's
/// own wordings, and every key of every embedded PdfCraft catalog (which covers contextual,
/// plural and dynamically looked-up strings the scan can't see).
#[test]
fn translation_gaps_report() {
    const SHOWN: usize = 3;
    if !catalogs_embedded() {
        println!("{REPORT_START}\nTranslation gaps: skipped, built without craft-i18n (set CRAFT_I18N_DIR to a craft-i18n checkout)\n{REPORT_END}");
        return;
    }
    let keys = english_keys();
    let problems = I18N.check_all();
    let mut report = format!("Translation gaps: {} English strings; {} catalog rows skipped (they show in English)\n", keys.len(), problems.len());
    for lang in Lang::all().filter(|l| *l != Lang::EN) {
        let found = |context: &str, source: &str| lang.i18n().get(lang.lang, context, source).map(str::to_owned);
        let missing: Vec<&(String, String)> = keys
            .iter()
            .filter(|(context, source)| match context.as_str() {
                "" => found("", source).is_none(),
                // A contextual lookup falls back to the plain translation.
                context => found(context, source).is_none() && (context == "@plural" || found("", source).is_none()),
            })
            .collect();
        let kept = keys.iter().filter(|(context, source)| context.is_empty() && found("", source).as_ref() == Some(source)).count();
        let mut line = format!("  {:<8} {:>5} missing, {kept:>4} kept in English", lang.code(), missing.len());
        for (i, (context, source)) in missing.iter().take(SHOWN).enumerate() {
            let mut shown: String = source.chars().take(48).collect();
            if shown.len() < source.len() {
                shown.push('…');
            }
            let key = if context.is_empty() { format!("{shown:?}") } else { format!("{context} / {shown:?}") };
            line.push_str(if i == 0 { ": " } else { ", " });
            line.push_str(&key);
        }
        if missing.len() > SHOWN {
            line.push_str(", …");
        }
        report.push_str(&line);
        report.push('\n');
    }
    report.push_str(&unused_id_rows());
    println!("{REPORT_START}\n{report}{REPORT_END}");
}

/// The lines `cargo xtask i18n-report` prints from the test output lie between these.
const REPORT_START: &str = "=== translation gaps ===";
const REPORT_END: &str = "=== end of translation gaps ===";

/// Preferences ▸ Date format ▸ Language offers every interface language (and more: the date
/// languages stay when interface languages go), with the interface's names for them when the
/// catalogs are embedded.
#[test]
fn date_languages_are_the_interface_languages() {
    let dates: Vec<&str> = pdfcraft_engine::dates::DATE_LANGUAGES.iter().map(|l| l.code).collect();
    for l in &LANGUAGES {
        assert!(dates.contains(&l.code), "{} has no date language", l.code);
    }
    needs_catalogs!();
    for l in Lang::all() {
        let date = pdfcraft_engine::dates::date_language(l.code()).expect("a date language");
        assert_eq!(date.name, l.name(), "{}", l.code());
    }
}

/// The stale-draft notice remains discoverable after the UI modules are reorganized.
#[test]
fn properties_stale_notice_is_in_translation_scan() {
    assert!(ui_literals().contains("The document changed. Reopen Document Properties to edit the current version."));
}

/// A report, not a check: the notifications pasting an image and pinning a tool show, in each
/// language that has no translation for them yet (they show in English).
#[test]
fn image_paste_and_home_notifications_are_translated() {
    for language in Lang::all().filter(|l| *l != Lang::EN) {
        for source in ["Search…", "Image pasted", "No image on clipboard to paste", "Pinned {tool} to Home", "Unpinned {tool} from Home"] {
            if !has(language, source) {
                println!("{}: no translation for {source:?} (shows in English)", language.code());
            }
        }
    }
}

/// A build's own name replaces the original one wherever a string says it, and nowhere else.
#[test]
fn a_build_with_its_own_name_says_it_in_every_string() {
    assert_eq!(named_as("mPDF", "About PdfCraft"), "About mPDF");
    assert_eq!(
        named_as("mPDF", "Reopen the files that were open when PdfCraft last closed"),
        "Reopen the files that were open when mPDF last closed"
    );
    assert_eq!(named_as("mPDF", "Keyboard shortcuts"), "Keyboard shortcuts", "a string without the name is untouched");
    assert_eq!(named_as(ORIGINAL_NAME, "About PdfCraft"), "About PdfCraft", "the original keeps its name");
    // The second ask returns the string kept by the first.
    assert!(std::ptr::eq(named_as("mPDF", "About PdfCraft"), named_as("mPDF", "About PdfCraft")));
    assert_eq!(named_as("Other", "About PdfCraft"), "About Other", "another name does not read the first one's strings");
}

/// The starting language is the one the build names, when it is offered; otherwise the system's.
#[test]
fn a_build_starts_in_the_language_it_names() {
    let named = |language| Brand { name: "mPDF", language };
    assert_eq!(starting_lang(Some(&named(Some("en")))), Some(Lang::EN));
    assert_eq!(starting_lang(Some(&named(Some("xx")))), None, "an unknown code falls back to the system language");
    assert_eq!(starting_lang(Some(&named(None))), None);
    assert_eq!(starting_lang(None), None);
}

/// The strings this fork adds have German of their own, used only for German.
#[test]
fn the_forks_own_strings_are_in_german() {
    for (english, german) in LOCAL_DE {
        assert_ne!(english, german);
        assert_eq!(english.matches('{').count(), german.matches('{').count(), "{english}: the holes differ");
        assert_eq!(english.contains("{pages}"), german.contains("{pages}"), "{english}: the page list");
    }
    assert_eq!(local(Lang::EN, "Behind text and images"), None);
}

/// What the rename dialog says when another tab is in the way is the text that has German here:
/// one for the same file open twice, one for a name another tab saves under.
#[test]
fn the_rename_refusals_about_another_tab_are_in_german() {
    let dialog = include_str!("../dialogs/rename_ui.rs");
    let said: Vec<_> = LOCAL_DE.iter().filter(|(english, _)| english.starts_with("Couldn't rename {name}:")).collect();
    assert_eq!(said.len(), 2);
    for (english, german) in said {
        assert!(dialog.contains(&format!("\"{english}\"")), "the dialog shows another text than the one translated: {english}");
        assert!(german.starts_with("{name} konnte nicht umbenannt werden:"), "{german}");
    }
}

/// Every reason the rename dialog gives is a text that has German here, and none is the engine's
/// own text, which is English in every language.
#[test]
fn every_reason_a_rename_is_refused_for_has_german_here() {
    let dialog = include_str!("../dialogs/rename_ui.rs");
    let body = dialog.split("\nfn refusal(").nth(1).and_then(|rest| rest.split("\n}\n").next()).expect("the function that gives the reasons");
    let texts: Vec<&str> = body.split("tl!(").skip(1).filter_map(|call| call.split('"').nth(1)).collect();
    assert_eq!(texts.len(), 16, "{texts:?}");
    for text in texts {
        assert!(LOCAL_DE.iter().any(|(english, _)| *english == text), "no German for {text:?}");
    }
    let outside = dialog.split("mod tests {").next().unwrap_or_default();
    assert!(!outside.contains("RichText::new(e.to_string())") && !outside.contains("&e.to_string()"), "an engine error shown as it is");
}

/// A saved language mPDF no longer offers follows the operating system when mPDF offers its
/// language, and otherwise Auto, which starts in the build's own language (German in mPDF); an
/// unknown value is left to the caller.
#[test]
fn a_removed_saved_language_follows_the_operating_system() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        move || env_lang(move |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
    };
    assert_eq!(migrate_removed("ja", env(&[("LANG", "ja_JP.UTF-8")])), Some(AUTO), "an OS language mPDF doesn't offer: Auto");
    assert_eq!(migrate_removed("FR", env(&[])), Some(AUTO));
    assert_eq!(migrate_removed("ja", env(&[("LANG", "en_US.UTF-8")])), Some("en"));
    assert_eq!(migrate_removed("xx", env(&[("LANG", "en_US.UTF-8")])), None, "not a language PdfCraft offered");
    assert_eq!(migrate_removed("de", env(&[("LANG", "en_US.UTF-8")])), None, "still offered");
    // Under unit tests the OS language is unknown, so restoring gives Auto.
    let mut app = crate::PdfCraftApp::default();
    app.set_option("language", "en").unwrap();
    app.restore(r#"{"language":"ja"}"#);
    assert_eq!(app.language, AUTO);
    app.set_option("language", "en").unwrap();
    app.restore(r#"{"language":"xx"}"#);
    assert_eq!(app.language, "en", "an unknown value keeps the current setting");
    needs_catalogs!();
    assert_eq!(migrate_removed("ja", env(&[("LANG", "pl_PL.UTF-8")])), Some("pl"), "a Polish system gets Polish");
    assert_eq!(migrate_removed("zh-hans", env(&[("LC_ALL", "de_AT.UTF-8")])), Some("de"));
}

/// Interface strings that read the same in German: names, units, abbreviations, numbers and
/// placeholders only, and the contributors table's technical columns.
const SAME_IN_GERMAN: &[&str] = &[
    "+Bin",
    "+LOC",
    "ΔLOC",
    "−Bin",
    "−LOC",
    "April",
    "August",
    "September",
    "November",
    "Atelier",
    "Bytes",
    "CMYK",
    "RGB",
    "USB",
    "ZIP",
    "Commits",
    "PRs",
    "Token  ·  ",
    "DN: ",
    "Details",
    "Duplex",
    "Editorial",
    "Executive",
    "Format",
    "Format:",
    "Hand",
    "Hand (H)",
    "Heritage",
    "Horizontal",
    "JavaScript",
    "Link",
    "Logo",
    "Microsoft Word (.docx)",
    "Name",
    "Name (A–Z)",
    "Name:",
    "OK",
    "Optional",
    "Original",
    "PDF/A…",
    "PDF/X…",
    "PIN",
    "Plugins",
    "PostScript / EPS",
    "Poster",
    "Preflight",
    "RAM {gb} GB",
    "Rich Text Format (.rtf)",
    "Scanner",
    "Sepia",
    "Sienna",
    "Simulation: {profile}",
    "Standard (96 ppi)",
    "Standard (Inter)",
    "Standards",
    "Status",
    "System",
    "Tags",
    "Text",
    "Version",
    "Version {v}",
    "Zoom",
    "Zoom (Z)",
    "`{command}` {when}",
    "{0}: {1}",
    "{field}: {e}",
    "{font}, {size} pt",
    "{month} {y}",
    "{n} {kind}",
    "{why} ({n})",
];

/// mPDF starts in German: every string the interface looks up has German, from the shared
/// catalogs or from this fork's own (`LOCAL_DE`), unless it reads the same ([`SAME_IN_GERMAN`]).
/// The strings are those of [`english_keys`]; ones the source scan can't see (a label passed as a
/// variable) are checked where they are shown.
#[test]
fn every_interface_string_has_german() {
    needs_catalogs!();
    let de = Lang::from_code("de").expect("de registered");
    let missing: Vec<String> = english_keys()
        .into_iter()
        .filter(|(context, source)| context.is_empty() && tr(de, source) == source && !SAME_IN_GERMAN.contains(&source.as_str()))
        .map(|(_, source)| source)
        .collect();
    assert!(missing.is_empty(), "{} strings have no German:\n{}", missing.len(), missing.join("\n"));
}

/// The `(one, other)` English forms of every [`trn`] call in `source` whose forms are literals.
fn plurals_in(source: &str) -> std::collections::BTreeSet<(String, String)> {
    let mut plurals = std::collections::BTreeSet::new();
    // Comments and character literals blanked: a `'('` or an example call in a comment isn't code.
    let code = code_only(source);
    let mut rest = code.as_str();
    while let Some((_, after)) = rest.split_once("trn(") {
        rest = after;
        // The call's arguments, split at its own commas.
        let (mut args, mut arg, mut depth, mut quoted, mut escaped) = (Vec::new(), String::new(), 0, false, false);
        for c in after.chars() {
            if quoted {
                escaped = c == '\\' && !escaped;
                quoted = !(c == '"' && !escaped);
            } else if c == '"' {
                quoted = true;
            } else if "([{".contains(c) {
                depth += 1;
            } else if ")]}".contains(c) {
                if depth == 0 {
                    args.push(std::mem::take(&mut arg));
                    break;
                }
                depth -= 1;
            } else if c == ',' && depth == 0 {
                args.push(std::mem::take(&mut arg));
                continue;
            }
            arg.push(c);
        }
        let literal = |arg: Option<&String>| -> Option<String> {
            let arg = arg?.trim();
            arg.starts_with('"').then(|| rust_unescape(arg).expect("plural literal escapes"))
        };
        if let (Some(one), Some(other)) = (literal(args.get(2)), literal(args.get(3))) {
            plurals.insert((one, other));
        }
    }
    plurals
}

/// `source` with its comments and character literals blanked out (newlines kept), strings and
/// raw strings left as they are: what is code and what it says, for a scan that splits calls.
fn code_only(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let blank = |s: &str, out: &mut String| out.extend(s.chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
    let mut i = 0;
    while i < bytes.len() {
        let rest = &source[i..];
        let Some(c) = rest.chars().next() else { break };
        let len = if rest.starts_with("//") {
            let n = rest.find('\n').unwrap_or(rest.len());
            blank(&rest[..n], &mut out);
            n
        } else if rest.starts_with("/*") {
            let n = block_comment_len(rest).unwrap_or(rest.len());
            blank(&rest[..n], &mut out);
            n
        } else if rest.starts_with("r\"") || rest.starts_with("r#\"") || rest.starts_with("r##\"") {
            let hashes = rest[1..].bytes().take_while(|b| *b == b'#').count();
            let close = format!("\"{}", "#".repeat(hashes));
            let n = rest[2 + hashes..].find(&close).map_or(rest.len(), |e| 2 + hashes + e + close.len());
            out.push_str(&rest[..n]);
            n
        } else if c == '"' {
            let mut escaped = false;
            let end = rest[1..].char_indices().find_map(|(j, c)| {
                let closes = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                closes.then_some(j)
            });
            let n = end.map_or(rest.len(), |e| e + 2);
            out.push_str(&rest[..n]);
            n
        } else if c == '\'' {
            // A character literal ('(', '\'', '\u{2026}'), not a lifetime ('a).
            let lit = if rest[1..].starts_with('\\') {
                rest[2..].find('\'').map(|e| e + 3)
            } else {
                rest[1..].chars().next().filter(|c| rest[1 + c.len_utf8()..].starts_with('\'')).map(|c| c.len_utf8() + 2)
            };
            match lit {
                Some(n) => {
                    blank(&rest[..n], &mut out);
                    n
                }
                None => {
                    out.push(c);
                    c.len_utf8()
                }
            }
        } else {
            out.push(c);
            c.len_utf8()
        };
        i += len.max(1);
    }
    out
}

/// The text of the Rust string literal `lit` (quotes included), its escapes decoded as Rust
/// decodes them (`\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\'`, `\u{…}`, a line continuation).
fn rust_unescape(lit: &str) -> Option<String> {
    let body = lit.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            'u' => {
                (chars.next()? == '{').then_some(())?;
                let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                out.push(char::from_u32(u32::from_str_radix(&hex.replace('_', ""), 16).ok()?)?);
            }
            '\n' => {
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// [`plurals_in`] the whole UI source, test modules aside.
fn ui_plurals() -> std::collections::BTreeSet<(String, String)> {
    ui_sources().iter().flat_map(|source| plurals_in(source)).collect()
}

/// Every counted wording the interface says has German for one and for many: "1 interaktive
/// Formularfelder" was the plain sentence for both.
#[test]
fn every_counted_string_has_german() {
    needs_catalogs!();
    let de = Lang::from_code("de").expect("de registered");
    let plurals = ui_plurals();
    assert!(plurals.contains(&("{n} page".to_owned(), "{n} pages".to_owned())), "the scan finds trn calls");
    let missing: Vec<String> = plurals
        .into_iter()
        .filter(|(one, other)| {
            let english = |form: &str, n: &str| form.replace("{n}", n);
            // A German plural of its own, in a catalog or here: the plain sentence `trn` falls
            // back on says one and many alike, which may be wrong for one.
            let catalog = de.i18n().trn_plain(de.lang, 1, one, other) != english(one, "1")
                && de.i18n().trn_plain(de.lang, 2, one, other) != english(other, "2");
            let local = LOCAL_DE_PLURAL.iter().any(|row| row.0 == one && row.1 == other);
            !(catalog || local)
        })
        .map(|(one, other)| format!("{one} | {other}"))
        .collect();
    assert!(missing.is_empty(), "{} counted strings have no German:\n{}", missing.len(), missing.join("\n"));
}

/// The form notice counts its fields in German: one field is singular.
#[test]
fn the_form_notice_counts_its_fields_in_german() {
    needs_catalogs!();
    let de = Lang::from_code("de").expect("de registered");
    let (one, other) = ("This document contains {n} interactive form field.", "This document contains {n} interactive form fields.");
    assert_eq!(trn(de, 1, one, other), "Dieses Dokument enthält 1 interaktives Formularfeld.");
    assert_eq!(trn(de, 3, one, other), "Dieses Dokument enthält 3 interaktive Formularfelder.");
    assert_eq!(trn(Lang::EN, 1, one, other), "This document contains 1 interactive form field.");
    // A language with only the plain plural sentence keeps saying it, not English.
    let pl = Lang::from_code("pl").expect("pl registered");
    let plain = tr(pl, other);
    if plain != other {
        assert_eq!(trn(pl, 3, one, other), plain.replace("{n}", "3"));
    }
}

/// A wording this fork changed to say mPDF keeps the translation the catalogs have for what it
/// said before, in German and Polish, saying mPDF there too. The signature details panel shows
/// the signing layer's wordings through [`words`], so these are what it shows.
#[test]
fn a_renamed_wording_keeps_its_translation() {
    needs_catalogs!();
    for (now, before) in RENAMED {
        assert!(!now.contains(ORIGINAL_NAME) && before.replace(ORIGINAL_NAME, "mPDF") == *now, "{now}");
        for code in ["de", "pl"] {
            let lang = Lang::from_code(code).expect("embedded");
            let Some(catalog) = lang.i18n().get(lang.lang, "", before) else {
                continue;
            };
            // The interface's own renaming isn't on under tests: the catalog's words come back.
            assert_eq!(tr(lang, now), catalog, "{code}: {now}");
        }
    }
    let pl = Lang::from_code("pl").expect("embedded");
    set_current(pl);
    for wording in pdfcraft_engine::sign::pdf::WORDINGS.iter().filter(|w| w.contains("mPDF")) {
        assert_ne!(words(wording), *wording, "the Polish signature details say {wording:?} in English");
    }
    set_current(Lang::EN);
}

/// A wording this fork changed keeps its Polish when the catalog only translates the earlier one:
/// the JavaScript note in a form field's tooltip is Polish in the Polish interface.
#[test]
fn a_changed_wording_keeps_its_polish() {
    needs_catalogs!();
    let pl = Lang::from_code("pl").expect("embedded");
    for (english, polish) in LOCAL_PL {
        assert_ne!(english, polish);
        assert_eq!(tr(pl, english), *polish, "{english}");
    }
    assert_eq!(tr(pl, "Has JavaScript actions"), "Zawiera akcje JavaScript");
    // Other languages are untouched by the Polish table.
    assert_eq!(tr(Lang::EN, "Has JavaScript actions"), "Has JavaScript actions");
}

/// What the app says when a flatten left the form's fields is a text that has German here.
#[test]
fn the_fields_not_flattened_notice_is_in_german() {
    let source = include_str!("../editing.rs");
    let body = source.split("fn fields_not_flattened_message(").nth(1).expect("the message");
    let texts: Vec<&str> = body.split("tl!(").skip(1).filter_map(|call| call.split('"').nth(1)).collect();
    // Its two sentences, the reason given for each field and what a field without a name is.
    assert_eq!(texts.len(), 22, "{texts:?}");
    for text in texts {
        assert!(LOCAL_DE.iter().any(|(english, _)| *english == text), "no German for {text:?}");
    }
}
