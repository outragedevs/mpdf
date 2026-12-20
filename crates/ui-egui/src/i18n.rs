//! UI localisation. Strings in code stay English and are the default lookup keys; the craft-i18n
//! catalogs map them to display text at render time. Command ids, document text, file names, the
//! control channel, the CLI and MCP never see translated text, so agents and scripts are
//! unaffected. A string without a translation is shown in English, so coverage can grow
//! incrementally, and a missing translation never fails a build, a test or a release.
//!
//! The catalogs live in [storytold/craft-i18n](https://github.com/storytold/craft-i18n)
//! (`locales/<code>/common.tsv`, shared by the Crafting Apps, and `pdfcraft.tsv`), not in this
//! repository. `build.rs` embeds them from `CRAFT_I18N_DIR` (CI and releases check out the commit
//! in `craft-i18n.rev`); without it the build is English only. Lookup, fallback (PdfCraft's rows
//! over shared ones), plural forms (CLDR) and language names are the `craft-i18n` crate's
//! (craft-libs). Which languages are offered, how the system locale picks one, right to left and
//! `{name}` placeholders stay here.
//!
//! # Adding or changing a translation
//! In craft-i18n: add rows to `locales/<code>/pdfcraft.tsv` (its `docs/integration.md`). They show
//! here once `craft-i18n.rev` moves to a commit that has them. A feature PR here adds the English
//! only.
//!
//! # Adding a language
//! 1. craft-i18n gets `locales/<code>/pdfcraft.tsv` with its `@id language.name` row.
//! 2. Add one row to [`LANGUAGES`] (code, right to left), and its English name to
//!    [`Lang::english_name`].
//!
//! The Preferences dropdown and the system-locale match pick it up from there.
//!
//! # Looking strings up
//! - `tl!` / [`t`]: a plain string in the current language. [`tr`]: in a given one.
//! - [`tr_ctx`] (`tl_ctx!` in UI code): when one English word needs different translations.
//! - [`tr_id`]: a command-id keyed string with the English label as fallback (menu items), so a
//!   translation survives rewording of the English text and can differ per command.
//! - [`trn`]: plural-aware (`{n}` is filled in). [`fmt`]: fill `{name}` placeholders after [`tr`];
//!   translators may reorder placeholders freely.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

use craft_i18n::I18n;

include!(concat!(env!("OUT_DIR"), "/craft_i18n.rs"));

/// The embedded catalogs, offering exactly the languages in [`LANGUAGES`]. Built on first use; a
/// locale is parsed on its first lookup.
static I18N: LazyLock<I18n> = LazyLock::new(|| {
    let offered: Vec<&str> = LANGUAGES.iter().map(|l| l.code).collect();
    let (i18n, problems) = I18n::new(CRAFT_I18N, &offered);
    for problem in problems {
        log::warn!("interface catalogs: {problem}");
    }
    i18n
});

/// The `language` preference value that follows the system locale.
pub const AUTO: &str = "auto";

/// One UI language PdfCraft offers, when its catalogs are embedded: what the app needs beyond
/// them. Its name and translations come from craft-i18n.
pub struct LangInfo {
    /// BCP 47 code, lowercase (`de`, `pl`). Also the `language` preference value and
    /// the craft-i18n locale.
    pub code: &'static str,
    /// The language is written right to left. Catalogs stay in logical order: the egui 0.37 fork
    /// owns bidi shaping/reordering (E5/E12), so preordering here would reverse Arabic twice.
    pub rtl: bool,
}

/// How many languages [`LANGUAGES`] lists.
const LANGUAGE_COUNT: usize = 3;

/// The languages mPDF offers: English, German and Polish (the other catalogs of craft-i18n are
/// not embedded, why/removed-features.md). English first: it is the fallback and the source
/// language.
pub static LANGUAGES: [LangInfo; LANGUAGE_COUNT] = [
    LangInfo { code: "en", rtl: false },
    // German (informal "du"); every `de-*` locale (`de-DE`, `de-AT`, `de-CH` ...) resolves here.
    LangInfo { code: "de", rtl: false },
    // Polish; every `pl-*` locale (`pl-pl`, `pl_pl.UTF-8`) resolves here.
    LangInfo { code: "pl", rtl: false },
];

/// Per language of [`LANGUAGES`], the (context, source) keys of PdfCraft's own catalog as written
/// (escaped), read on first use ([`Lang::has_own`]).
static OWN_ROWS: [OnceLock<HashSet<(&'static str, &'static str)>>; LANGUAGE_COUNT] = [const { OnceLock::new() }; LANGUAGE_COUNT];

/// A language the UI can be shown in: English, or one of [`LANGUAGES`] whose catalogs are
/// embedded.
#[derive(Clone, Copy)]
pub struct Lang {
    lang: craft_i18n::Lang,
    /// The catalogs it is looked up in: the embedded ones ([`I18N`]), or a test fixture's.
    catalogs: Option<&'static I18n>,
}

impl std::fmt::Debug for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lang({})", self.code())
    }
}

impl PartialEq for Lang {
    fn eq(&self, other: &Self) -> bool {
        self.code() == other.code()
    }
}

impl Eq for Lang {}

impl Lang {
    pub const EN: Lang = Lang { lang: craft_i18n::Lang::EN, catalogs: None };

    fn i18n(self) -> &'static I18n {
        self.catalogs.unwrap_or_else(|| LazyLock::force(&I18N))
    }

    fn info(self) -> Option<&'static LangInfo> {
        let code = self.code();
        LANGUAGES.iter().find(|l| l.code == code)
    }

    pub fn code(self) -> &'static str {
        self.i18n().code(self.lang)
    }

    /// A language by its exact code (any case): one of [`LANGUAGES`] whose catalogs are embedded.
    pub fn from_code(code: &str) -> Option<Lang> {
        let info = LANGUAGES.iter().find(|l| l.code.eq_ignore_ascii_case(code))?;
        I18N.from_code(info.code).map(|lang| Lang { lang, catalogs: None })
    }

    /// Resolve the `language` preference: a language code, or [`AUTO`] (and anything unknown,
    /// e.g. a code from a newer version) to follow the system locale.
    pub fn from_pref(pref: &str) -> Lang {
        Lang::from_code(pref).unwrap_or_else(system_lang)
    }

    /// Every language the interface can be shown in: [`LANGUAGES`] in order, those whose catalogs
    /// are embedded (English alone in a build without craft-i18n).
    pub fn all() -> impl Iterator<Item = Lang> {
        LANGUAGES.iter().filter_map(|l| Lang::from_code(l.code))
    }

    /// Every registered language in the order a picker lists them: English first (the source
    /// language and the fallback), then the rest by their own name with accents folded, so
    /// Čeština sits under C rather than after Z. Names in other scripts follow the Latin ones in
    /// code point order: Greek, Cyrillic, Arabic, then the CJK languages.
    pub fn for_picker() -> Vec<Lang> {
        Self::for_picker_by(Lang::name)
    }

    /// [`for_picker`](Self::for_picker), ordered by the names the picker actually shows.
    ///
    /// `shown` must return each language's displayed name. Pass [`Lang::picker_name`] to keep a
    /// Latin-script fallback with the other Latin names when a script's face is missing, rather
    /// than sorting it into a block of unrenderable labels.
    pub fn for_picker_by(mut shown: impl FnMut(Lang) -> &'static str) -> Vec<Lang> {
        let mut rest: Vec<Lang> = Lang::all().filter(|l| l.code() != Lang::EN.code()).collect();
        rest.sort_by_cached_key(|l| name_sort_key(shown(*l)));
        std::iter::once(Lang::EN).chain(rest).collect()
    }

    /// The language's name in itself (its `@id language.name` row), shown in the Preferences
    /// dropdown.
    pub fn name(self) -> &'static str {
        self.i18n().name(self.lang)
    }

    /// The language's name in English, used by [`picker_name`](Self::picker_name) when this
    /// build's fonts cannot draw [`name`](Self::name).
    pub fn english_name(self) -> &'static str {
        english_language_name(self.code())
    }

    /// The name to show in the language picker: the native name when the current fonts can draw
    /// it, otherwise the English name. With egui 0.37's default `MissingGlyphPolicy::Panic`, a
    /// native name whose script has no face (for example Hindi in a build without a Devanagari
    /// face and with installed fonts turned off) would otherwise abort while the list opens.
    pub fn picker_name(self, drawable: impl FnOnce(&str) -> bool) -> &'static str {
        if drawable(self.name()) { self.name() } else { self.english_name() }
    }

    /// Whether the language is written right to left. Lookups stay logical; the egui fork
    /// shapes and reorders each run for display (see [`LangInfo::rtl`]).
    pub fn rtl(self) -> bool {
        self.info().is_some_and(|l| l.rtl)
    }

    /// Whether PdfCraft's own catalog (`pdfcraft.tsv`, not the shared `common.tsv`) has the row
    /// (`context`, `source`). The shared catalog's `@id` rows are keyed by the other apps' command
    /// ids, which can name another command (in Bulgarian and Indonesian its `file.close` row holds
    /// an id rather than a label), so command-id lookups ask this; every `@id` row PdfCraft had is
    /// in its own catalog. A test fixture has no shared catalog: its rows are its own.
    fn has_own(self, context: &str, source: &str) -> bool {
        if let Some(fixture) = self.catalogs {
            return fixture.get(self.lang, context, source).is_some();
        }
        let code = self.code();
        let Some(slot) = LANGUAGES.iter().position(|l| l.code == code).and_then(|i| OWN_ROWS.get(i)) else { return false };
        let rows: &HashSet<(&str, &str)> = slot.get_or_init(|| {
            let app = CRAFT_I18N.iter().find(|(c, ..)| c.eq_ignore_ascii_case(code)).map_or("", |(_, _, app)| *app);
            app.lines()
                .filter(|l| !l.starts_with('#'))
                .filter_map(|l| {
                    let mut columns = l.split('\t');
                    Some((columns.next()?, columns.next()?))
                })
                .collect()
        });
        let escape = |s: &str| s.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t");
        rows.contains(&(escape(context).as_str(), escape(source).as_str()))
    }

    /// The embedded catalog texts this language reads, the shared one then PdfCraft's; none for
    /// English. For checks that the interface fonts draw every translation.
    pub fn catalog_texts(self) -> impl Iterator<Item = &'static str> {
        let code = self.code();
        CRAFT_I18N.iter().filter(move |(c, ..)| c.eq_ignore_ascii_case(code)).flat_map(|(_, shared, app)| [*shared, *app])
    }
}

/// Whether this build embeds the craft-i18n catalogs (`CRAFT_I18N_DIR` was set). Without them the
/// interface is English only; tests that need a translation skip with a note.
pub fn catalogs_embedded() -> bool {
    !CRAFT_I18N.is_empty()
}

/// The canonical `language` preference for user input: [`AUTO`] or a registered code (any case).
/// `None` for anything else, so callers can keep the current setting.
pub fn normalize_pref(pref: &str) -> Option<&'static str> {
    if pref.eq_ignore_ascii_case(AUTO) {
        return Some(AUTO);
    }
    Lang::from_code(pref).map(Lang::code)
}

/// Candidate language codes for a locale tag, most specific first: `de_AT.UTF-8` → `de-at`,
/// `de`.
fn candidates(tag: &str) -> Vec<String> {
    let base = tag.split(['.', '@']).next().unwrap_or("").replace('_', "-").to_ascii_lowercase();
    let parts: Vec<&str> = base.split('-').filter(|p| !p.is_empty()).collect();
    (1..=parts.len()).rev().map(|n| parts.get(..n).unwrap_or_default().join("-")).collect()
}

/// The registered language for a locale tag such as `de_DE.UTF-8`, `de-DE`; `None` if the
/// language isn't supported. `C`/`POSIX` mean English.
pub fn lang_from_tag(tag: &str) -> Option<Lang> {
    let cands = candidates(tag);
    if matches!(cands.first().map(String::as_str), Some("c" | "posix")) {
        return Some(Lang::EN);
    }
    cands.iter().find_map(|c| Lang::from_code(c))
}

/// The system language (cached). English when it can't be determined.
pub fn system_lang() -> Lang {
    // Tests drive the UI by its English labels whatever the developer's locale is. This covers
    // the unit tests; the integration tests link the library as it ships, where `cfg!(test)` is
    // off, so each of their harnesses pins the `language` option to `en` instead.
    if cfg!(test) {
        return Lang::EN;
    }
    // A build that names a starting language uses it instead of the system's (when its catalog
    // is embedded); Preferences still offers every language.
    if let Some(lang) = starting_lang(BRAND.get()) {
        return lang;
    }
    static SYSTEM: OnceLock<Lang> = OnceLock::new();
    *SYSTEM.get_or_init(detect_system_lang)
}

fn detect_system_lang() -> Lang {
    detect_os_lang().unwrap_or(Lang::EN)
}

/// The interface languages PdfCraft offered that mPDF doesn't (why/removed-features.md): a
/// settings file can still name one.
const REMOVED_LANGUAGES: [&str; 33] = [
    "ja", "zh-hans", "zh-hant", "cs", "pt-br", "es", "fr", "ru", "kk", "bg", "te", "hu", "uk", "it", "ar", "ckb", "fa", "sl", "bs", "el", "tr", "lt",
    "id", "vi", "fi", "nb", "sq", "th", "ca", "ro", "lo", "hi", "ko",
];

/// The `language` preference that replaces a saved language mPDF no longer offers: the
/// operating system's language when it is one mPDF offers, else [`AUTO`], which starts in the
/// build's own language (German in mPDF). `None` when `saved` isn't such a language, so the
/// caller keeps the current setting as for any unknown value.
pub fn migrated_pref(saved: &str) -> Option<&'static str> {
    migrate_removed(saved, || {
        // Under unit tests the system language is English, whatever the developer's locale is.
        if cfg!(test) {
            return None;
        }
        static OS: OnceLock<Option<Lang>> = OnceLock::new();
        *OS.get_or_init(detect_os_lang)
    })
}

/// [`migrated_pref`] with the operating system's language from `os`.
fn migrate_removed(saved: &str, os: impl FnOnce() -> Option<Lang>) -> Option<&'static str> {
    let saved = saved.trim();
    if !REMOVED_LANGUAGES.iter().any(|code| code.eq_ignore_ascii_case(saved)) {
        return None;
    }
    Some(os().map_or(AUTO, Lang::code))
}

/// The operating system's language when mPDF offers it: the locale variables, then the macOS
/// preferred-languages list or the Windows display languages.
fn detect_os_lang() -> Option<Lang> {
    if let Some(l) = env_lang(|var| std::env::var(var).ok()) {
        return Some(l);
    }
    // Apps started from the Finder don't inherit LANG: use the macOS preferred-languages list.
    // The absolute path keeps a `defaults` earlier on PATH from running; any failure means English.
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("/usr/bin/defaults").args(["read", "-g", "AppleLanguages"]).output()
        && out.status.success()
        && let Some(l) = first_supported(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(l);
    }
    #[cfg(target_os = "windows")]
    if let Some(l) = windows_ui_language().as_deref().and_then(first_supported) {
        return Some(l);
    }
    None
}

/// The language the locale variables name, `LC_ALL` first, then `LC_MESSAGES`, then `LANG`;
/// `var` reads one.
fn env_lang(var: impl Fn(&str) -> Option<String>) -> Option<Lang> {
    ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|name| var(name).and_then(|v| language_override(&v)))
}

/// A named locale can override the display language. The neutral C/POSIX locale (`C.UTF-8`
/// too), often inherited from a launcher or a shell, names no language: the next source decides
/// (the next variable, then the macOS preferred-languages list or the Windows display languages),
/// on every system, so migrating a removed language under `LC_ALL=C` follows the user's language.
fn language_override(tag: &str) -> Option<Lang> {
    let tag = tag.trim();
    if matches!(candidates(tag).first().map(String::as_str), Some("c" | "posix")) {
        return None;
    }
    lang_from_tag(tag)
}

/// The Windows display languages in preference order, one tag per line, queried once when Auto
/// first resolves. `sys-locale` asks Windows directly (`GetUserPreferredUILanguages`), so no
/// process is started.
#[cfg(target_os = "windows")]
fn windows_ui_language() -> Option<String> {
    let tags: Vec<String> = sys_locale::get_locales().collect();
    (!tags.is_empty()).then(|| tags.join("\n"))
}

/// The first supported language in a macOS `defaults read` list or Windows UI-culture output.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn first_supported(list: &str) -> Option<Lang> {
    list.split(['(', ')', ',', '"', '\n']).map(str::trim).filter(|s| !s.is_empty()).find_map(lang_from_tag)
}

thread_local! {
    // Per thread, as in PhotoCraft: independent app and test threads (kittest harnesses run in
    // parallel) must not change each other's drawing language.
    static CURRENT: Cell<Lang> = const { Cell::new(Lang::EN) };
}

/// Set the UI language for drawing (the shell calls this once per frame from the preference), so
/// widgets can translate without every call site carrying a language around.
pub fn set_current(lang: Lang) {
    CURRENT.set(lang);
}

/// The language the UI is drawn in.
/// `label` as it reads inside a sentence ("add a text box"): lowercased, except in languages
/// that capitalise nouns (German), where lowercasing would misspell it.
pub fn in_sentence(label: &str) -> std::borrow::Cow<'_, str> {
    match current().code() {
        "de" => std::borrow::Cow::Borrowed(label),
        _ => std::borrow::Cow::Owned(label.to_lowercase()),
    }
}

/// The translation of `english` in upper case, for section titles.
pub fn upper_label(english: &str) -> String {
    tr(current(), english).to_uppercase()
}

pub fn current() -> Lang {
    CURRENT.get()
}

/// Does `lang` have a catalog entry for this plain string? (English never does: it is the source.)
pub fn has(lang: Lang, s: &str) -> bool {
    lang.i18n().get(lang.lang, "", s).is_some()
}

/// Translate an English UI string into the current language ([`tr`] with [`current`]).
pub fn t(s: &str) -> &str {
    tr(current(), s)
}

/// The name of a keyboard key, distinct from a command such as Delete. Missing key-name
/// translations use the English key name, never a plain command translation.
pub fn key_name(s: &str) -> &str {
    let lang = current();
    lang.i18n().get(lang.lang, "key", s).unwrap_or(s)
}

/// Translate an English UI string; unknown strings come back unchanged.
pub fn tr(lang: Lang, s: &str) -> &str {
    if let Some(own) = local_override(lang, s) {
        return named(own);
    }
    let said = lang.i18n().t(lang.lang, s);
    if said != s {
        return named(said);
    }
    if let Some(own) = local(lang, s) {
        return named(own);
    }
    // A wording this fork changed to say mPDF: the catalogs' row for what it said before.
    if let Some(before) = RENAMED.iter().find(|(now, _)| *now == s).map(|(_, before)| *before) {
        let said = lang.i18n().t(lang.lang, before);
        if said != before {
            return named(said);
        }
    }
    named(s)
}

/// German overrides where this fork prefers informal "du" over a shared catalog entry that
/// addresses the user with formal "Sie". Checked before the shared catalogs in [`tr`].
const LOCAL_DE_OVERRIDES: &[(&str, &str)] = &[
    ("Pin your favorite tools here for quick access.", "Hefte deine bevorzugten Werkzeuge hier an, um schnell darauf zuzugreifen."),
    ("Select tools to display on your Home page for quick access.", "Wähle Werkzeuge für den Schnellzugriff auf deiner Startseite aus."),
    (
        "This document hides the toolbars and panels. Press {key} to show them.",
        "Dieses Dokument blendet die Werkzeugleisten und Bereiche aus. Drücke {key}, um sie einzublenden.",
    ),
    (
        "This request comes from the document, not PdfCraft. Only enter a password if you trust this document.",
        "Diese Anfrage stammt vom Dokument, nicht von PdfCraft. Gib ein Passwort nur ein, wenn du diesem Dokument vertraust.",
    ),
    (
        "{name}, {date} and {time} become your name, the date and the time.",
        "{name}, {date} und {time} werden zu deinem Namen, dem Datum und der Uhrzeit.",
    ),
];

/// This fork's override of `s`, taking precedence over the shared catalogs.
fn local_override(lang: Lang, s: &str) -> Option<&'static str> {
    if lang.code() != "de" {
        return None;
    }
    LOCAL_DE_OVERRIDES.iter().find(|(english, _)| *english == s).map(|(_, said)| *said)
}

/// Wordings this fork changed to say mPDF where they said PdfCraft, with what they said before,
/// which the shared catalogs still translate. The translation then says mPDF too ([`named`]).
const RENAMED: &[(&str, &str)] = &[
    ("About mPDF", "About PdfCraft"),
    ("mPDF can't check this signature yet: {}.", "PdfCraft can't check this signature yet: {}."),
    (
        "The certificate of {} has critical extensions mPDF does not recognize, so it is not used to vouch for {}.",
        "The certificate of {} has critical extensions PdfCraft does not recognize, so it is not used to vouch for {}.",
    ),
    (
        "The signer's certificate has critical extensions mPDF does not recognize ({}).",
        "The signer's certificate has critical extensions PdfCraft does not recognize ({}).",
    ),
    (
        "This form has too many fields, or a field name too long, for mPDF to read them all. Any signature among the rest is not listed, so the document is treated as signed.",
        "This form has too many fields, or a field name too long, for PdfCraft to read them all. Any signature among the rest is not listed, so the document is treated as signed.",
    ),
    (
        "the text recognition models are not installed (reinstall mPDF, or set PDFCRAFT_MODELS to the folder that holds them)",
        "the text recognition models are not installed (reinstall PdfCraft, or set PDFCRAFT_MODELS to the folder that holds them)",
    ),
];

/// The language `brand` starts in, if it names one whose catalog is embedded.
fn starting_lang(brand: Option<&Brand>) -> Option<Lang> {
    brand.and_then(|b| b.language).and_then(Lang::from_code)
}

/// The name the interface strings are written with.
const ORIGINAL_NAME: &str = "PdfCraft";

/// What a build of this fork calls itself and the language it starts in.
#[derive(Clone, Copy, Debug)]
pub struct Brand {
    /// Shown wherever the interface says the app's name.
    pub name: &'static str,
    /// The language code used while the `language` preference follows the system; `None` keeps
    /// the system language.
    pub language: Option<&'static str>,
}

/// Unset in the library as tests link it: they find the interface by its original English labels.
static BRAND: OnceLock<Brand> = OnceLock::new();

/// Name the app and choose its starting language. The desktop app calls this once, before the
/// first frame; a later call changes nothing.
pub fn set_brand(brand: Brand) {
    let _ = BRAND.set(brand);
}

/// The app's name as the interface shows it.
pub fn product_name() -> &'static str {
    BRAND.get().map_or(ORIGINAL_NAME, |b| b.name)
}

/// The most strings [`named`] keeps. Interface strings are a fixed set far below this; the cap
/// only bounds the memory if a caller ever passes text of its own.
const NAMED_LIMIT: usize = 4096;

/// `s` with the app's name in place of the original one, when [`set_brand`] gave one.
fn named(s: &str) -> &str {
    BRAND.get().map_or(s, |brand| named_as(brand.name, s))
}

/// [`named`] for a given `name`.
fn named_as<'a>(name: &str, s: &'a str) -> &'a str {
    if name == ORIGINAL_NAME || !s.contains(ORIGINAL_NAME) {
        return s;
    }
    static NAMED: LazyLock<Mutex<HashMap<String, &'static str>>> = LazyLock::new(Mutex::default);
    let mut kept = NAMED.lock().unwrap_or_else(PoisonError::into_inner);
    // One build has one name; the name is in the key so a second one can't read the first's.
    let key = format!("{name}\u{0}{s}");
    if let Some(known) = kept.get(&key) {
        return known;
    }
    if kept.len() >= NAMED_LIMIT {
        return s;
    }
    // Kept for the life of the process, like the catalogs: callers hold these as borrowed strings.
    let renamed: &'static str = Box::leak(s.replace(ORIGINAL_NAME, name).into_boxed_str());
    kept.insert(key, renamed);
    renamed
}

/// German for the strings this fork adds, which the shared catalogs don't have.
const LOCAL_DE: &[(&str, &str)] = &[
    ("Couldn't add the cover sheet: {e}", "Das Deckblatt konnte nicht eingefügt werden: {e}"),
    ("Couldn't add the stamp {name}: {e}", "Der Stempel {name} konnte nicht eingefügt werden: {e}"),
    ("Cover sheet: put it behind this page", "Deckblatt: hinter diese Seite legen"),
    ("Stamp: put a signature under this page's text", "Stempel: Unterschrift unter den Text dieser Seite legen"),
    ("{name}: use a PNG or JPEG image", "{name}: Verwende ein PNG- oder JPEG-Bild"),
    (
        "This stamp is a GIF, PCX or JPEG 2000 image, which mPDF no longer reads. Create it again from a PNG, JPEG, TIFF or BMP image, or delete it.",
        "Dieser Stempel ist ein GIF-, PCX- oder JPEG-2000-Bild, das mPDF nicht mehr liest. Erstelle ihn erneut aus einem PNG-, JPEG-, TIFF- oder BMP-Bild oder lösche ihn.",
    ),
    (
        "What you were typing on was removed, closed or locked, or could no longer be identified, so your text was not added to the document: “{text}”",
        "Das, worauf du geschrieben hast, wurde entfernt, geschlossen oder gesperrt oder ließ sich nicht mehr eindeutig zuordnen; dein Text wurde deshalb nicht in das Dokument übernommen: „{text}“",
    ),
    (
        "PdfCraft keeps this action in the file, but doesn't run it: nothing runs because the pointer passes over a field.",
        "PdfCraft behält diese Aktion in der Datei, führt sie aber nicht aus: Wenn der Mauszeiger nur über ein Feld fährt, läuft nichts ab.",
    ),
    ("(1 of {n})", "(1 von {n})"),
    ("Keep", "Behalten"),
    ("Discard text", "Text verwerfen"),
    ("Copy and close", "Kopieren und schließen"),
    ("and {n} more", "und {n} weitere"),
    ("Text you typed is not in any document", "Von dir eingegebener Text steht in keinem Dokument"),
    (
        "Closing would lose it. It can't be saved with a document or recovered later: copy it, or discard it.",
        "Beim Schließen ginge er verloren. Er lässt sich weder mit einem Dokument speichern noch später wiederherstellen: Kopiere ihn oder verwirf ihn.",
    ),
    (
        "Copy or discard the text that was set aside before pages are removed or steps undone.",
        "Kopiere oder verwirf den zurückgestellten Text, bevor Seiten entfernt oder Schritte rückgängig gemacht werden.",
    ),
    (
        "What you are typing into its fields and text boxes is discarded as well.",
        "Auch was du gerade in seine Felder und Textfelder eingibst, wird verworfen.",
    ),
    (
        "The drawing was not finished: the page it was on was removed or could no longer be identified.",
        "Die Zeichnung wurde nicht fertiggestellt: ihre Seite wurde entfernt oder ließ sich nicht mehr eindeutig zuordnen.",
    ),
    (
        "The document changed before this could be done. Please do it again.",
        "Das Dokument hat sich geändert, bevor dies ausgeführt werden konnte. Bitte führe es erneut aus.",
    ),
    ("Copy text", "Text kopieren"),
    ("the document has no file yet: save it first", "das Dokument hat noch keine Datei: Speichere es zuerst"),
    (
        "the document has unsaved changes: save them before renaming",
        "das Dokument hat nicht gespeicherte Änderungen: Speichere es vor dem Umbenennen",
    ),
    ("the name is empty", "der Name ist leer"),
    ("a file name can't contain {c}", "ein Dateiname darf {c} nicht enthalten"),
    ("a file name can't contain control characters", "ein Dateiname darf keine Steuerzeichen enthalten"),
    ("a file name can't end with a dot", "ein Dateiname darf nicht mit einem Punkt enden"),
    ("{stem} is a name Windows reserves for a device", "{stem} ist ein Name, den Windows für ein Gerät reserviert"),
    ("a file name can be at most {limit} bytes", "ein Dateiname darf höchstens {limit} Byte lang sein"),
    (
        "the full path would be over this system's limit of {limit} characters: use a shorter name",
        "der vollständige Pfad wäre länger als die {limit} Zeichen, die dieses System zulässt: Wähle einen kürzeren Namen",
    ),
    ("a file named {name} already exists in that folder", "in diesem Ordner gibt es bereits eine Datei mit dem Namen {name}"),
    ("the document is no longer open", "das Dokument ist nicht mehr geöffnet"),
    (
        "the file is open in another program, or you don't have permission",
        "die Datei ist in einem anderen Programm geöffnet, oder dir fehlt die Berechtigung",
    ),
    ("the file is no longer where it was opened from", "die Datei ist nicht mehr dort, wo sie geöffnet wurde"),
    (
        "this drive can't rename the file safely: rename it in the file manager, then open it again",
        "auf diesem Laufwerk lässt sich die Datei nicht sicher umbenennen: Benenne sie im Dateimanager um und öffne sie dann erneut",
    ),
    ("the same file is open in another tab", "dieselbe Datei ist in einem anderen Tab geöffnet"),
    ("a document open in another tab saves under that name", "ein Dokument in einem anderen Tab wird unter diesem Namen gespeichert"),
    (
        "What was typed in a password field was discarded, as the field was removed, closed or locked, or could no longer be identified.",
        "Die Eingabe in einem Passwortfeld wurde verworfen, weil das Feld entfernt, geschlossen oder gesperrt wurde oder nicht mehr eindeutig erkannt werden konnte.",
    ),
    (
        "PdfCraft works offline. No telemetry, no account, and no cloud processing.",
        "PdfCraft funktioniert offline. Keine Telemetrie, kein Konto und keine Cloud-Verarbeitung.",
    ),
    ("Behind text and images", "Hinter Text und Bildern"),
    ("Add image behind the text", "Bild hinter dem Text hinzufügen"),
    (
        "A picture covers this page (a scan?), so the image behind its text won't show.",
        "Ein Bild bedeckt diese Seite (ein Scan?), deshalb ist das Bild hinter dem Text nicht zu sehen.",
    ),
    (
        "Page {pages} changed after an image was put behind its text, so its own white backdrop stays off. It looks the same on white paper.",
        "Seite {pages} wurde geändert, nachdem ein Bild hinter den Text gelegt wurde; ihr eigener weißer Hintergrund bleibt deshalb aus. Auf weißem Papier sieht sie gleich aus.",
    ),
    (
        "Pages {pages} changed after an image was put behind their text, so their own white backdrops stay off. They look the same on white paper.",
        "Die Seiten {pages} wurden geändert, nachdem ein Bild hinter den Text gelegt wurde; ihre eigenen weißen Hintergründe bleiben deshalb aus. Auf weißem Papier sehen sie gleich aus.",
    ),
    (
        "The form fields were not flattened, because a field can't be baked into the page as the file stores it: {fields}.",
        "Die Formularfelder wurden nicht reduziert, weil sich ein Feld nicht so in die Seite übernehmen lässt, wie die Datei es speichert: {fields}.",
    ),
    (
        "The form fields were not flattened, because {count} fields can't be baked into the page as the file stores them: {fields}.",
        "Die Formularfelder wurden nicht reduziert, weil sich {count} Felder nicht so in die Seite übernehmen lassen, wie die Datei sie speichert: {fields}.",
    ),
    (
        "the form leaves its look to the viewer, so the stored one may not show its value",
        "das Formular überlässt sein Aussehen dem Anzeigeprogramm, daher zeigt das gespeicherte den Wert womöglich nicht",
    ),
    ("its look shows ? for a character its font can't draw", "sein Aussehen zeigt ? für ein Zeichen, das seine Schrift nicht darstellen kann"),
    ("it has no stored appearance that can be drawn", "es hat kein gespeichertes Aussehen, das sich zeichnen lässt"),
    ("it is hidden", "es ist ausgeblendet"),
    ("its layer can't be carried into the page", "seine Ebene lässt sich nicht in die Seite übernehmen"),
    (
        "its widget is written into the page's annotation list itself, so it can't be checked",
        "sein Widget steht direkt in der Anmerkungsliste der Seite und lässt sich daher nicht prüfen",
    ),
    ("its widget is on a page that wasn't chosen", "sein Widget liegt auf einer Seite, die nicht ausgewählt wurde"),
    (
        "it has a value but no widget on a page to bake it into",
        "es hat einen Wert, aber kein Widget auf einer Seite, in das er übernommen werden könnte",
    ),
    ("it can't be read as a form field", "es lässt sich nicht als Formularfeld lesen"),
    ("it would still be in the form once the others were baked", "es bliebe im Formular, nachdem die anderen übernommen wären"),
    (
        "this dynamic form was never laid out, so it has no fields to bake",
        "dieses dynamische Formular wurde nie aufgebaut und hat daher keine Felder zum Übernehmen",
    ),
    ("a page couldn't take the baked fields", "eine Seite konnte die übernommenen Felder nicht aufnehmen"),
    ("its chosen option couldn't be baked with it", "seine gewählte Option ließ sich nicht mit übernehmen"),
    ("its look couldn't be checked", "sein Aussehen ließ sich nicht prüfen"),
    ("its look doesn't show its value", "sein Aussehen zeigt seinen Wert nicht"),
    ("object {number}", "Objekt {number}"),
    ("entry {index} of page {page}'s annotations", "Eintrag {index} der Anmerkungen von Seite {page}"),
    ("entry {index} of the form's field list", "Eintrag {index} der Feldliste des Formulars"),
    ("the form", "das Formular"),
    ("the XFA form", "das XFA-Formular"),
    ("; 1 file had warnings (see the Action Wizard)", "; 1 Datei mit Hinweisen (siehe Aktionsassistent)"),
    ("; {n} files had warnings (see the Action Wizard)", "; {n} Dateien mit Hinweisen (siehe Aktionsassistent)"),
    ("Notes from the last run", "Hinweise aus dem letzten Lauf"),
    ("Earlier output was left out to keep the console small.", "Ältere Ausgaben wurden ausgelassen, damit die Konsole klein bleibt."),
    (
        "Couldn't rename {name}: the same file is open in another tab. Close that tab, then rename.",
        "{name} konnte nicht umbenannt werden: Dieselbe Datei ist in einem anderen Tab geöffnet. Schließe diesen Tab und benenne die Datei dann um.",
    ),
    (
        "Couldn't rename {name}: a document open in another tab saves under that name. Close that tab or save it under another name, then rename.",
        "{name} konnte nicht umbenannt werden: Ein Dokument in einem anderen Tab wird unter diesem Namen gespeichert. Schließe diesen Tab oder speichere das Dokument unter einem anderen Namen und benenne die Datei dann um.",
    ),
    (
        "Couldn't save {name} as {file}: a document open in another tab saves under that name. Close that tab or choose another name.",
        "{name} konnte nicht als {file} gespeichert werden: Ein Dokument in einem anderen Tab wird unter diesem Namen gespeichert. Schließe diesen Tab oder wähle einen anderen Namen.",
    ),
    (
        "This action can't run: mPDF no longer has its steps ({steps}). Edit it to add steps.",
        "Diese Aktion kann nicht ausgeführt werden: mPDF hat ihre Schritte ({steps}) nicht mehr. Bearbeite sie, um Schritte hinzuzufügen.",
    ),
    ("Steps mPDF no longer has were left out: {steps}.", "Schritte, die mPDF nicht mehr hat, wurden ausgelassen: {steps}."),
    ("Detect form fields", "Formularfelder erkennen"),
    ("{step} (removed from mPDF)", "{step} (aus mPDF entfernt)"),
    (
        "this file type can't be converted; use a PDF, a PNG, JPEG, TIFF or BMP image, or a .txt file",
        "dieser Dateityp lässt sich nicht umwandeln; verwende ein PDF, ein PNG-, JPEG-, TIFF- oder BMP-Bild oder eine .txt-Datei",
    ),
    ("Couldn't use {name}: {why}", "{name} konnte nicht verwendet werden: {why}"),
    ("{name}: use a PNG, JPEG, TIFF or BMP image", "{name}: Verwende ein PNG-, JPEG-, TIFF- oder BMP-Bild"),
    ("; skipped: {list}", "; übersprungen: {list}"),
    ("This action has no steps to run.", "Diese Aktion hat keine Schritte, die ausgeführt werden können."),
    (
        "Bates numbering was removed from mPDF; use page numbers such as <<1>> or <<Page 1 of n>> instead",
        "Die Bates-Nummerierung wurde aus mPDF entfernt; verwende stattdessen Seitenzahlen wie <<1>> oder <<Page 1 of n>>",
    ),
    ("Based on {name}, an open-source PDF application.", "Basiert auf {name}, einer Open-Source-PDF-Anwendung."),
    ("mPDF modifications: {author}", "mPDF-Anpassungen: {author}"),
    ("1 line", "1 Zeile"),
    ("{n} lines", "{n} Zeilen"),
    ("A CMap maps a character code to a CID above 65535", "Eine CMap ordnet einem Zeichencode eine CID über 65535 zu"),
    ("A graphics state has a halftone phase (HTP)", "Ein Grafikzustand hat eine Rasterphase (HTP)"),
    ("A graphics state has a rendering intent that isn't a name", "Ein Grafikzustand hat eine Wiedergabeabsicht, die kein Name ist"),
    ("A graphics state has a transfer function (TR)", "Ein Grafikzustand hat eine Transferfunktion (TR)"),
    ("A graphics state has a transfer function (TR2) other than Default", "Ein Grafikzustand hat eine andere Transferfunktion (TR2) als Default"),
    (
        "A graphics state has the rendering intent {}, which isn't a standard one",
        "Ein Grafikzustand hat die Wiedergabeabsicht {}, die keine Standardabsicht ist",
    ),
    (
        "A graphics state uses the blend mode {}, which ISO 32000-1 doesn't define",
        "Ein Grafikzustand verwendet den Füllmodus {}, den ISO 32000-1 nicht definiert",
    ),
    ("A halftone has a HalftoneName", "Ein Raster hat einen HalftoneName"),
    (
        "A halftone has a transfer function, which only a non-primary colorant's halftone may have",
        "Ein Raster hat eine Transferfunktion, die nur das Raster einer Nicht-Primärfarbe haben darf",
    ),
    ("A halftone has type {}: only types 1 and 5 are allowed", "Ein Raster hat den Typ {}: Zulässig sind nur die Typen 1 und 5"),
    ("A halftone's HalftoneType is missing or isn't an integer", "Der HalftoneType eines Rasters fehlt oder ist keine ganze Zahl"),
    ("A link or special file, which isn't followed", "Eine Verknüpfung oder Sonderdatei, der nicht gefolgt wird"),
    ("A name is longer than 127 bytes", "Ein Name ist länger als 127 Byte"),
    (
        "A real number is outside ±3.403 × 10³⁸, or nonzero but within ±1.175 × 10⁻³⁸",
        "Eine reelle Zahl liegt außerhalb von ±3,403 × 10³⁸ oder ist ungleich null, aber innerhalb von ±1,175 × 10⁻³⁸",
    ),
    (
        "A script edited here can be at most 256 KiB long; that change wasn't made.",
        "Ein hier bearbeitetes Skript darf höchstens 256 KiB lang sein; diese Änderung wurde nicht vorgenommen.",
    ),
    ("A signature is still waiting for its approval.", "Eine Signatur wartet noch auf ihre Freigabe."),
    ("A string is longer than 32767 bytes", "Eine Zeichenkette ist länger als 32767 Byte"),
    ("Add Tools to Hotbar", "Werkzeuge zur Schnellleiste hinzufügen"),
    ("Alignment", "Ausrichtung"),
    ("An integer is outside the 32-bit range", "Eine ganze Zahl liegt außerhalb des 32-Bit-Bereichs"),
    (
        "Approve the signature on the device (for mSzafir: in CloudSigner's window and the mSzafir app)…",
        "Gib die Signatur auf dem Gerät frei (bei mSzafir: im Fenster von CloudSigner und in der mSzafir-App)…",
    ),
    ("Black and white (binarize)", "Schwarzweiß (binarisieren)"),
    ("Close menu", "Menü schließen"),
    ("Columns and rows must each be 1 to 99.", "Spalten und Zeilen müssen jeweils zwischen 1 und 99 liegen."),
    ("Couldn't be read: {reason}", "Konnte nicht gelesen werden: {reason}"),
    ("Creep:", "Bundzuwachs:"),
    ("Crop image", "Bild zuschneiden"),
    ("Custom calculation script:", "Eigenes Berechnungsskript:"),
    ("Detecting paper…", "Papier wird erkannt…"),
    ("Detecting…", "Wird erkannt…"),
    ("Dock navigation rail on Left", "Navigationsleiste links andocken"),
    ("Dock navigation rail on Right", "Navigationsleiste rechts andocken"),
    ("Drag hotbar", "Schnellleiste ziehen"),
    ("Edit attachment description", "Beschreibung des Anhangs bearbeiten"),
    ("Edit description", "Beschreibung bearbeiten"),
    ("Esc leaves full screen", "Esc beendet den Vollbildmodus"),
    (
        "Every line set in the style chosen for a level becomes a bookmark of that level, under a new first bookmark.",
        "Jede Zeile in dem für eine Ebene gewählten Stil wird zu einem Lesezeichen dieser Ebene, unter einem neuen ersten Lesezeichen.",
    ),
    (
        "Extend the docked toolbar along the entire side. Choose a side above to enable.",
        "Die angedockte Werkzeugleiste über die ganze Seite verlängern. Wähle dazu oben eine Seite.",
    ),
    ("Float", "Schwebend"),
    ("Folder", "Ordner"),
    ("Freehand-Highlight", "Freihand-Hervorhebung"),
    ("Full screen fills the screen with one page at a time", "Vollbild zeigt jeweils eine Seite bildschirmfüllend"),
    ("Full-side strip", "Leiste über die ganze Seite"),
    ("General & Interface", "Allgemein & Oberfläche"),
    ("Hotbar settings", "Einstellungen der Schnellleiste"),
    ("Hotbar settings / add tools", "Einstellungen der Schnellleiste / Werkzeuge hinzufügen"),
    ("Hotbar tools", "Werkzeuge der Schnellleiste"),
    ("Import bookmarks", "Lesezeichen importieren"),
    ("Inherit Zoom", "Zoom übernehmen"),
    ("Invert middle-button drag", "Ziehen mit der mittleren Maustaste umkehren"),
    ("Larger than 512 MiB", "Größer als 512 MiB"),
    ("Layout & Sizing", "Layout & Größe"),
    ("Less", "Weniger"),
    ("Level {n}", "Ebene {n}"),
    ("Listing the folder…", "Ordnerinhalt wird gelesen…"),
    ("Load to edit", "Zum Bearbeiten laden"),
    ("Loading {name}…", "{name} wird geladen…"),
    (
        "Lowering this forgets the oldest files. At 0 there is no list.",
        "Ein kleinerer Wert entfernt die ältesten Dateien. Bei 0 gibt es keine Liste.",
    ),
    (
        "Matches: {matches}. Files with matches: {files}. PDFs read to the end: {searched} of {found}.",
        "Treffer: {matches}. Dateien mit Treffern: {files}. Vollständig gelesene PDFs: {searched} von {found}.",
    ),
    (
        "Metadata stream {object} writes the namespace {namespace} with the prefix {written}, not {prefix}",
        "Der Metadatenstrom {object} schreibt den Namensraum {namespace} mit dem Präfix {written}, nicht {prefix}",
    ),
    (
        "Metadata stream {object} writes the namespace {namespace} without a prefix, not with {prefix}",
        "Der Metadatenstrom {object} schreibt den Namensraum {namespace} ohne Präfix, nicht mit {prefix}",
    ),
    (
        "Moves each sheet's pages toward the fold by this much more than the sheet outside it, so the margins match once the booklet is folded and trimmed.",
        "Verschiebt die Seiten jedes Bogens um diesen Betrag weiter zum Falz als die des äußeren Bogens, damit die Ränder nach dem Falzen und Beschneiden der Broschüre übereinstimmen.",
    ),
    ("Navigation rail side", "Seite der Navigationsleiste"),
    ("New bookmarks from text styles", "Neue Lesezeichen aus Textstilen"),
    ("New bookmarks from text styles…", "Neue Lesezeichen aus Textstilen…"),
    ("No printers match.", "Kein Drucker passt."),
    ("Not searched: {n}", "Nicht durchsucht: {n}"),
    (
        "Only web (http, https) and email addresses open, and PdfCraft asks first, as for other links.",
        "Nur Web- (http, https) und E-Mail-Adressen werden geöffnet, und PdfCraft fragt vorher nach, wie bei anderen Links.",
    ),
    ("Open web and email addresses written in the page text", "Im Seitentext geschriebene Web- und E-Mail-Adressen öffnen"),
    ("Optimizing… reading page {d} of {t}", "Optimierung läuft… Seite {d} von {t} wird gelesen"),
    ("Optimizing… reading the pages", "Optimierung läuft… die Seiten werden gelesen"),
    ("Page Properties", "Seiteneigenschaften"),
    ("Page Setup…", "Seite einrichten…"),
    ("Page properties…", "Seiteneigenschaften…"),
    ("Page setup dialog is not available on this system.", "Der Dialog „Seite einrichten“ ist auf diesem System nicht verfügbar."),
    (
        "Page {} has a boundary smaller than 3 or larger than 14400 units",
        "Seite {} hat einen Seitenrahmen kleiner als 3 oder größer als 14400 Einheiten",
    ),
    (
        "Page {} has transparency but no device-independent blending colour space or PDF/A output intent",
        "Seite {} hat Transparenz, aber keinen geräteunabhängigen Farbraum für die Transparenzverrechnung und keine PDF/A-Ausgabebedingung",
    ),
    ("Pages that couldn't be read: {n}", "Seiten, die nicht gelesen werden konnten: {n}"),
    (
        "Panning or auto-scrolling with the middle (wheel) button moves the page the other way.",
        "Verschieben oder automatisches Blättern mit der mittleren Taste (Mausrad) bewegt die Seite in die andere Richtung.",
    ),
    ("Paste bookmarks", "Lesezeichen einfügen"),
    ("Pause", "Pausieren"),
    (
        "PdfCraft's checks found no problems for {level}. This is not a validator result.",
        "Die Prüfungen von PdfCraft haben für {level} keine Probleme gefunden. Dies ist kein Ergebnis eines Validators.",
    ),
    (
        "PdfCraft's checks now find no problems for {level}. This is not a validator result. Save to keep the changes.",
        "Die Prüfungen von PdfCraft finden für {level} jetzt keine Probleme mehr. Dies ist kein Ergebnis eines Validators. Speichere, um die Änderungen zu behalten.",
    ),
    ("Pixels", "Pixel"),
    ("Prepare grouped text", "Gruppierten Text vorbereiten"),
    ("Reading file {n} of {total}: {name}", "Datei {n} von {total} wird gelesen: {name}"),
    ("Recent files to keep", "Anzahl zuletzt verwendeter Dateien"),
    ("Remove from hotbar", "Aus der Schnellleiste entfernen"),
    ("Remove scan speckle", "Scanflecken entfernen"),
    (
        "Remove this leaf tag from reading order and mark its direct content as an artifact",
        "Dieses Blatt-Tag aus der Lesereihenfolge entfernen und seinen direkten Inhalt als Artefakt kennzeichnen",
    ),
    ("Search a folder", "Ordner durchsuchen"),
    ("Search a folder…", "Ordner durchsuchen…"),
    ("Search all tools…", "Alle Werkzeuge durchsuchen…"),
    ("Search printers", "Drucker suchen"),
    ("Search settings…", "Einstellungen durchsuchen…"),
    ("Searching a folder needs the desktop app", "Zum Durchsuchen eines Ordners wird die Desktop-App benötigt"),
    ("Secured", "Gesichert"),
    (
        "Selects paper size and orientation from the printer driver. For paper tray, print quality or other driver defaults, use Properties…",
        "Wählt Papierformat und Ausrichtung über den Druckertreiber. Für Papierfach, Druckqualität oder andere Treibervorgaben verwende Eigenschaften…",
    ),
    (
        "Separation colour spaces named {} differ in their alternate space or tint transform",
        "Separationsfarbräume mit dem Namen {} unterscheiden sich in ihrem Ersatzfarbraum oder ihrer Tonwerttransformation",
    ),
    ("Show tab numbers", "Tab-Nummern anzeigen"),
    ("Show the current page number over the document", "Aktuelle Seitenzahl über dem Dokument anzeigen"),
    (
        "Signed and saved to {path}. The document changed while the signature was being approved; those changes aren't in the signed file.",
        "Signiert und unter {path} gespeichert. Das Dokument hat sich geändert, während die Signatur freigegeben wurde; diese Änderungen sind nicht in der signierten Datei.",
    ),
    ("Some content could not be read for device colour", "Ein Teil des Inhalts konnte für die Gerätefarbe nicht gelesen werden"),
    ("Stick to a side:", "An einer Seite andocken:"),
    ("Stopped at {limit} matches.", "Bei {limit} Treffern angehalten."),
    ("Stopped before the end.", "Vor dem Ende angehalten."),
    ("Stopped: too many files took too long to read.", "Angehalten: Zu viele Dateien brauchten zu lange zum Lesen."),
    ("Straighten pages scanned sideways or upside down", "Seitlich oder kopfüber gescannte Seiten aufrichten"),
    ("Straighten skewed text lines", "Schiefe Textzeilen gerade ausrichten"),
    ("Subscript", "Tiefgestellt"),
    ("Superscript", "Hochgestellt"),
    ("Tab Order", "Tab-Reihenfolge"),
    (
        "The XMP extension schema container in metadata stream {object} holds no rdf:Bag",
        "Der Container der XMP-Erweiterungsschemas im Metadatenstrom {object} enthält kein rdf:Bag",
    ),
    (
        "The XMP extension schema container in metadata stream {object} holds {found}, not one rdf:Bag",
        "Der Container der XMP-Erweiterungsschemas im Metadatenstrom {object} enthält {found}, nicht ein rdf:Bag",
    ),
    (
        "The XMP extension schema {schema} in metadata stream {object} describes {item} with an empty {entry} entry",
        "Das XMP-Erweiterungsschema {schema} im Metadatenstrom {object} beschreibt {item} mit einem leeren Eintrag {entry}",
    ),
    (
        "The XMP extension schema {schema} in metadata stream {object} describes {item} without a {entry} entry",
        "Das XMP-Erweiterungsschema {schema} im Metadatenstrom {object} beschreibt {item} ohne Eintrag {entry}",
    ),
    (
        "The XMP extension schema {schema} in metadata stream {object} has an empty {entry} entry",
        "Das XMP-Erweiterungsschema {schema} im Metadatenstrom {object} hat einen leeren Eintrag {entry}",
    ),
    (
        "The XMP extension schema {schema} in metadata stream {object} has no {entry} entry",
        "Das XMP-Erweiterungsschema {schema} im Metadatenstrom {object} hat keinen Eintrag {entry}",
    ),
    (
        "The XMP property {property} in metadata stream {object} should have the value type {type}",
        "Die XMP-Eigenschaft {property} im Metadatenstrom {object} sollte den Werttyp {type} haben",
    ),
    (
        "The XMP property {property} in metadata stream {object}, written {written}, should have the value type {type}",
        "Die XMP-Eigenschaft {property} im Metadatenstrom {object}, geschrieben als {written}, sollte den Werttyp {type} haben",
    ),
    (
        "The creep moves the innermost sheet's pages too far for this many pages. Reduce Creep.",
        "Der Bundzuwachs verschiebt die Seiten des innersten Bogens bei so vielen Seiten zu weit. Verringere den Bundzuwachs.",
    ),
    (
        "The document changed. Reopen Document Properties to edit the current version.",
        "Das Dokument hat sich geändert. Öffne die Dokumenteigenschaften erneut, um die aktuelle Fassung zu bearbeiten.",
    ),
    ("The file doesn't start with a %PDF-1.0 to %PDF-1.7 header line", "Die Datei beginnt nicht mit einer Kopfzeile %PDF-1.0 bis %PDF-1.7"),
    ("The file header isn't followed by a comment of four bytes above 127", "Auf die Dateikopfzeile folgt kein Kommentar aus vier Bytes über 127"),
    (
        "The file identifier (ID) in the trailer isn't two non-empty strings",
        "Die Dateikennung (ID) im Trailer besteht nicht aus zwei nicht leeren Zeichenketten",
    ),
    ("The halftone for the colorant {} has no transfer function", "Das Raster für die Farbe {} hat keine Transferfunktion"),
    ("The rest are left out of this list.", "Die übrigen fehlen in dieser Liste."),
    ("The reverse sides were cancelled: their document was closed.", "Die Rückseiten wurden abgebrochen: ihr Dokument wurde geschlossen."),
    ("The scan was stopped: its document was closed.", "Der Scan wurde angehalten: Sein Dokument wurde geschlossen."),
    ("The search stopped unexpectedly.", "Die Suche wurde unerwartet beendet."),
    (
        "The spot colour {} of a DeviceN colour space isn't in its Colorants dictionary",
        "Die Volltonfarbe {} eines DeviceN-Farbraums steht nicht in seinem Colorants-Verzeichnis",
    ),
    ("The trailer has no file identifier (ID)", "Der Trailer hat keine Dateikennung (ID)"),
    ("This document has no text to make bookmarks from.", "Dieses Dokument hat keinen Text, aus dem sich Lesezeichen erstellen lassen."),
    (
        "This folder is too large or too deep to search all of it.",
        "Dieser Ordner ist zu groß oder zu tief verschachtelt, um ihn vollständig zu durchsuchen.",
    ),
    (
        "This form has too many fields, or a field name too long, for mPDF to read them all. Any signature among the rest is not listed, so the document is treated as signed.",
        "Dieses Formular hat zu viele Felder oder einen zu langen Feldnamen, als dass mPDF alle lesen könnte. Eine Signatur unter den übrigen wird nicht aufgeführt, deshalb wird das Dokument als signiert behandelt.",
    ),
    (
        "This large file is being read from disk to save memory, so it can't be edited, filled in or signed yet.",
        "Diese große Datei wird zum Sparen von Arbeitsspeicher von der Festplatte gelesen und kann deshalb noch nicht bearbeitet, ausgefüllt oder signiert werden.",
    ),
    (
        "This script is too long to edit here ({kib} KiB); its start is shown. It is kept as it is.",
        "Dieses Skript ist zu lang, um es hier zu bearbeiten ({kib} KiB); sein Anfang wird angezeigt. Es bleibt unverändert erhalten.",
    ),
    (
        "This signature carries certification permissions, but the document does not name it as its certification, so it is checked as an approval signature.",
        "Diese Signatur trägt Zertifizierungsberechtigungen, aber das Dokument nennt sie nicht als seine Zertifizierung; sie wird deshalb als Genehmigungssignatur geprüft.",
    ),
    (
        "To print this large file, load all of it first with Load to edit.",
        "Um diese große Datei zu drucken, lade sie zuerst vollständig mit „Zum Bearbeiten laden“.",
    ),
    ("Too many windows for this document", "Zu viele Fenster für dieses Dokument"),
    ("Took too long to read", "Lesen dauerte zu lange"),
    ("Toolbar size", "Größe der Werkzeugleiste"),
    ("Tooltip", "QuickInfo"),
    ("Tooltip:", "QuickInfo:"),
    (
        "Turn off so that only Ctrl+L (⌘L on macOS) leaves full screen, as for a kiosk display.",
        "Ausschalten, damit nur Strg+L (⌘L unter macOS) den Vollbildmodus beendet, etwa für eine Kioskanzeige.",
    ),
    (
        "Turn off to keep the page display, such as continuous scrolling, in full screen.",
        "Ausschalten, um die Seitenanzeige, etwa fortlaufendes Blättern, im Vollbildmodus beizubehalten.",
    ),
    ("Unspecified", "Nicht angegeben"),
    ("Use Column Order", "Spaltenreihenfolge verwenden"),
    ("Use Document Structure", "Dokumentstruktur verwenden"),
    ("Use Row Order", "Zeilenreihenfolge verwenden"),
    ("Vertical layout", "Vertikale Anordnung"),
    ("bold", "fett"),
    ("by", "von"),
    ("italic", "kursiv"),
    ("locked field", "gesperrtes Feld"),
    ("the range selects more than {limit} pages", "der Bereich wählt mehr als {limit} Seiten aus"),
    ("Skip", "Überspringen"),
    ("My stamps", "Meine Stempel"),
    ("CONFIDENTIAL", "VERTRAULICH"),
    ("{name} (reduced).pdf", "{name} (verkleinert).pdf"),
    ("{name} (print).pdf", "{name} (Druck).pdf"),
    ("page {page} does not exist", "Seite {page} existiert nicht"),
    ("cancelled", "abgebrochen"),
    ("Unknown command: {command}", "Unbekannter Befehl: {command}"),
    (
        "Rendering: hayro (bootstrap) · UI: egui · Icons: Lucide (ISC) · Fonts: Inter, JetBrains Mono, Dancing Script (OFL)",
        "Darstellung: hayro (Bootstrap) · Oberfläche: egui · Symbole: Lucide (ISC) · Schriften: Inter, JetBrains Mono, Dancing Script (OFL)",
    ),
    ("of {count}", "von {count}"),
    ("This PDF has pages 1 to {count}: choose one of them.", "Dieses PDF hat die Seiten 1 bis {count}: Wähle eine davon."),
    ("{name}: use a PDF, or a PNG, JPEG, TIFF or BMP image", "{name}: Verwende ein PDF oder ein PNG-, JPEG-, TIFF- oder BMP-Bild"),
    // A wording this fork renamed ([`RENAMED`]) in its earlier form, still a key of the Polish
    // catalog, which the German catalog never had.
    (
        "This form has too many fields, or a field name too long, for PdfCraft to read them all. Any signature among the rest is not listed, so the document is treated as signed.",
        "Dieses Formular hat zu viele Felder oder einen zu langen Feldnamen, als dass PdfCraft alle lesen könnte. Eine Signatur unter den übrigen wird nicht aufgeführt, deshalb wird das Dokument als signiert behandelt.",
    ),
    ("Checking…", "Wird geprüft…"),
    (
        "The file couldn't be checked in the background. Please choose it again.",
        "Die Datei konnte nicht im Hintergrund geprüft werden. Bitte wähle sie erneut.",
    ),
    ("This PDF has no pages to use: choose another file.", "Dieses PDF hat keine verwendbaren Seiten: Wähle eine andere Datei."),
    (
        "Another file dialog is still open. This one will open when it closes.",
        "Ein anderer Dateidialog ist noch geöffnet. Dieser öffnet sich, sobald er geschlossen ist.",
    ),
    ("Couldn't open {name}: the background worker stopped", "{name} konnte nicht geöffnet werden: Der Hintergrundprozess wurde beendet"),
    ("Couldn't open {name}: {reason}", "{name} konnte nicht geöffnet werden: {reason}"),
    (
        "Not added: {names}. Combine takes PDFs, images and text files.",
        "Nicht hinzugefügt: {names}. Zusammenführen nimmt PDFs, Bilder und Textdateien an.",
    ),
    (
        "Part of the selected text is on a page whose text could not be read, so nothing was marked for redaction. Mark that page with a box instead.",
        "Ein Teil des markierten Texts liegt auf einer Seite, deren Text nicht gelesen werden konnte, daher wurde nichts zum Schwärzen markiert. Markiere diese Seite stattdessen mit einem Rahmen.",
    ),
    (
        "Signed and saved, but the form's postSign script couldn't finish: {e}",
        "Signiert und gespeichert, aber das postSign-Skript des Formulars konnte nicht beendet werden: {e}",
    ),
    (
        "The form asks for the attached file {name}, which this document doesn't have.",
        "Das Formular verlangt die angehängte Datei {name}, die dieses Dokument nicht enthält.",
    ),
    ("The image is marked for redaction. Apply it with Redact a PDF", "Das Bild ist zum Schwärzen markiert. Wende es mit „PDF schwärzen“ an"),
    ("Has JavaScript actions", "Hat JavaScript-Aktionen"),
    (
        "Bookmarks nested too deep to list could not be copied, so nothing was cut.",
        "Zu tief verschachtelte Lesezeichen konnten nicht kopiert werden, daher wurde nichts ausgeschnitten.",
    ),
    ("Bookmarks nested too deep to list were left out of the copy.", "Zu tief verschachtelte Lesezeichen wurden beim Kopieren ausgelassen."),
    (
        "Its {standard} identification couldn't be kept, so the file no longer says it conforms to {standard}.",
        "Die {standard}-Kennzeichnung konnte nicht erhalten werden, daher gibt die Datei nicht mehr an, {standard} zu entsprechen.",
    ),
    ("Its {standard} identification was written back on its own.", "Die {standard}-Kennzeichnung wurde gesondert wieder eingetragen."),
    ("PDF/A and PDF/UA", "PDF/A und PDF/UA"),
    (
        "The document changed while the dialog was open, so nothing was changed. Open Page properties again to set the tab order.",
        "Das Dokument hat sich geändert, während der Dialog geöffnet war, daher wurde nichts geändert. Öffne die Seiteneigenschaften erneut, um die Tab-Reihenfolge festzulegen.",
    ),
    (
        "The document changed while the dialog was open, so nothing was changed. Open the description editor again.",
        "Das Dokument hat sich geändert, während der Dialog geöffnet war, daher wurde nichts geändert. Öffne den Beschreibungseditor erneut.",
    ),
    (
        "The document's XMP metadata held the redacted text and was removed.",
        "Die XMP-Metadaten des Dokuments enthielten den geschwärzten Text und wurden entfernt.",
    ),
    ("{list} and {last}", "{list} und {last}"),
    // The Klassisch layout (`classic.rs`).
    (
        "Classic has a menu bar, one toolbar, the tools at the right and page navigation at the left. In Classic the panels keep these places.",
        "Klassisch hat eine Menüleiste, eine Werkzeugleiste, die Werkzeuge rechts und die Seitennavigation links. In Klassisch bleiben die Fenster an diesen Plätzen.",
    ),
    ("Close the tool", "Werkzeug schließen"),
    ("Collapse the tools pane ({key})", "Werkzeugfenster einklappen ({key})"),
    ("Expand the tools pane ({key})", "Werkzeugfenster ausklappen ({key})"),
    ("Customize quick tools…", "Schnellwerkzeuge anpassen …"),
    ("Find ({key})", "Suchen ({key})"),
    ("Hide toolbars ({key})", "Werkzeugleisten ausblenden ({key})"),
    ("Show menu bar ({key})", "Menüleiste einblenden ({key})"),
    ("Show or hide the menu bar", "Menüleiste ein- oder ausblenden"),
    ("More tools", "Weitere Werkzeuge"),
    ("No tools match", "Kein Werkzeug passt"),
    ("Search tools", "Werkzeuge suchen"),
    ("Previous page ({key})", "Vorherige Seite ({key})"),
    ("Next page ({key})", "Nächste Seite ({key})"),
    ("Read mode ({key})", "Lesemodus ({key})"),
    // Save as non-editable PDF (`fixed_pdf_ui.rs`).
    ("Save as non-editable PDF…", "Als nicht bearbeitbares PDF speichern…"),
    ("Save as non-editable PDF", "Nicht bearbeitbares PDF speichern"),
    (
        "Every page is saved as a flat image so text, numbers, cover sheets and stamps cannot be edited or moved. The open document stays unchanged.",
        "Jede Seite wird als flaches Bild gespeichert, damit Text, Zahlen, Deckblätter und Stempel nicht mehr bearbeitet oder verschoben werden können. Das geöffnete Dokument bleibt unverändert.",
    ),
    ("Standard (300 DPI — best sharpness)", "Standard (300 DPI – höchste Schärfe)"),
    ("Compact (200 DPI — usually smaller file for portals)", "Kompakt (200 DPI – meist kleinere Datei für Portale)"),
    ("Small (150 DPI — usually smallest file, e.g. for email)", "Klein (150 DPI – meist kleinste Datei, z. B. für E-Mail)"),
    ("Also lock document permissions (permissions password)", "Zusätzlich mit Bearbeitungsschutz versehen (Berechtigungspasswort)"),
    (
        "Not required — pages are already fixed as flat images. Some portals (e.g. banks, ELSTER) reject password-protected PDFs.",
        "Nicht erforderlich – die Seiten sind bereits als flache Bilder fixiert. Manche Portale (z. B. Banken, ELSTER) lehnen passwortgeschützte PDFs ab.",
    ),
    ("Permissions password (optional)", "Berechtigungspasswort (optional)"),
    ("Leave empty for a random password", "Leer lassen für ein zufälliges Passwort"),
    (
        "Opening the PDF remains password-free. Printing stays allowed; editing and copying are blocked.",
        "Das Öffnen des PDFs bleibt ohne Passwort möglich. Drucken bleibt erlaubt; Bearbeiten und Kopieren sind gesperrt.",
    ),
    ("Creating non-editable PDF…", "Nicht bearbeitbares PDF wird erstellt…"),
    ("Creating non-editable PDF… {d} of {t}", "Nicht bearbeitbares PDF wird erstellt… {d} von {t}"),
    ("Non-editable PDF cancelled", "Erstellung des nicht bearbeitbaren PDFs abgebrochen"),
    ("Saved non-editable PDF: {name} ({size})", "Nicht bearbeitbares PDF gespeichert: {name} ({size})"),
    ("Couldn't save non-editable PDF: {e}", "Nicht bearbeitbares PDF konnte nicht gespeichert werden: {e}"),
    (
        "Choose a new file name — overwriting an open document would replace the editable original.",
        "Wähle einen neuen Dateinamen – das Überschreiben eines geöffneten Dokuments würde das bearbeitbare Original ersetzen.",
    ),
    (
        "A non-editable PDF is already being created. Wait for it to finish before starting another.",
        "Ein nicht bearbeitbares PDF wird bereits erstellt. Warte bitte, bis der Vorgang abgeschlossen ist.",
    ),
    (" — check pages {pages} (rendering warnings)", " – bitte Seiten {pages} prüfen (Darstellungshinweise)"),
    (
        "The target file changed while creating the non-editable PDF, so nothing was overwritten. Please save again.",
        "Die Zieldatei wurde während der Erstellung geändert, daher wurde nichts überschrieben. Bitte speichere erneut.",
    ),
    (
        "A non-editable PDF is still being created — wait a moment or cancel it before closing.",
        "Ein nicht bearbeitbares PDF wird noch erstellt – warte kurz oder brich den Vorgang vor dem Schließen ab.",
    ),
    ("Resolution must be between 72 and 600 DPI.", "Die Auflösung muss zwischen 72 und 600 DPI liegen."),
    ("Image quality must be between 50 and 100.", "Die Bildqualität muss zwischen 50 und 100 liegen."),
    ("Invalid permissions password: {e}", "Ungültiges Berechtigungspasswort: {e}"),
    ("The document has no pages.", "Das Dokument hat keine Seiten."),
    ("Page {page} could not be rendered: {e}", "Seite {page} konnte nicht dargestellt werden: {e}"),
    (
        "Page {page} could not be rendered completely, so no file was written.",
        "Seite {page} konnte nicht vollständig dargestellt werden, daher wurde keine Datei gespeichert.",
    ),
    ("Page {page} has invalid page dimensions.", "Seite {page} hat ungültige Seitenmaße."),
    ("Page {page} exceeds the maximum PDF page size.", "Seite {page} überschreitet die maximale PDF-Seitengröße."),
    (
        "The file exceeded the {limit} MiB limit at page {page}. Try Compact (200 DPI), Small (150 DPI) or split the document.",
        "Die Datei hat bei Seite {page} das Limit von {limit} MiB überschritten. Versuche es mit Kompakt (200 DPI), Klein (150 DPI) oder teile das Dokument auf.",
    ),
    (
        "The file exceeded the {limit} MiB limit at page {page}. Try Small (150 DPI) or split the document.",
        "Die Datei hat bei Seite {page} das Limit von {limit} MiB überschritten. Versuche es mit Klein (150 DPI) oder teile das Dokument auf.",
    ),
    (
        "The file exceeded the {limit} MiB limit at page {page}. Split the document into smaller parts.",
        "Die Datei hat bei Seite {page} das Limit von {limit} MiB überschritten. Teile das Dokument in kleinere Teile auf.",
    ),
    ("Not enough memory to create the non-editable PDF.", "Nicht genügend Arbeitsspeicher zum Erstellen des nicht bearbeitbaren PDFs."),
    ("Could not generate a secure random password.", "Es konnte kein sicheres zufälliges Passwort erzeugt werden."),
    // Multi-window support (`new_window.rs`, `tab_context.rs`).
    ("New window", "Neues Fenster"),
    ("Open in new window", "In neuem Fenster öffnen"),
    ("New windows are not available here", "Neue Fenster sind hier nicht verfügbar"),
    ("Couldn't open a new window: {e}", "Ein neues Fenster konnte nicht geöffnet werden: {e}"),
    ("Save the document first to open it in a new window.", "Speichere das Dokument zuerst, um es in einem neuen Fenster zu öffnen."),
    (
        "Save the encrypted document first to open it in a new window.",
        "Speichere das verschlüsselte Dokument zuerst, um es in einem neuen Fenster zu öffnen.",
    ),
    (
        "Clear password fields or save the document first to open it in a new window.",
        "Leere Passwortfelder oder speichere das Dokument zuerst, um es in einem neuen Fenster zu öffnen.",
    ),
    ("Save the document first to revert to a saved version", "Speichere das Dokument zuerst, um auf eine gespeicherte Version zurückzusetzen"),
    (
        "Finish or discard the current text edit before opening in a new window.",
        "Schließe die aktuelle Textbearbeitung ab oder verwirf sie, bevor du das Dokument in einem neuen Fenster öffnest.",
    ),
    ("Couldn't open the handed-off document: {e}", "Übergebenes Dokument konnte nicht geöffnet werden: {e}"),
    (
        "This secondary window uses read-only settings. Change preferences in the primary PdfCraft window.",
        "Dieses zusätzliche Fenster nutzt schreibgeschützte Einstellungen. Ändere Einstellungen im ersten PdfCraft-Fenster.",
    ),
    ("Custom stamps can only be changed in the primary PdfCraft window.", "Eigene Stempel können nur im ersten PdfCraft-Fenster geändert werden."),
    (
        "Pinned folders can only be changed in the primary PdfCraft window.",
        "Angeheftete Ordner können nur im ersten PdfCraft-Fenster geändert werden.",
    ),
    ("Digital IDs can only be changed in the primary PdfCraft window.", "Digitale IDs können nur im ersten PdfCraft-Fenster geändert werden."),
    ("Custom actions can only be changed in the primary PdfCraft window.", "Eigene Aktionen können nur im ersten PdfCraft-Fenster geändert werden."),
    (
        "Recent files can only be cleared in the primary PdfCraft window.",
        "Zuletzt geöffnete Dateien können nur im ersten PdfCraft-Fenster gelöscht werden.",
    ),
    (
        "Trusted certificates can only be changed in the primary PdfCraft window.",
        "Vertrauenswürdige Zertifikate können nur im ersten PdfCraft-Fenster geändert werden.",
    ),
    (
        "Saved signatures can only be changed in the primary PdfCraft window.",
        "Gespeicherte Unterschriften können nur im ersten PdfCraft-Fenster geändert werden.",
    ),
    (
        "This secondary window uses read-only settings. A signature created here is for this window only.",
        "Dieses zusätzliche Fenster nutzt schreibgeschützte Einstellungen. Eine hier erstellte Unterschrift gilt nur für dieses Fenster.",
    ),
    ("Enable Acrobat JavaScript (this window only)", "Acrobat JavaScript aktivieren (nur in diesem Fenster)"),
    (
        "Settings couldn't be locked ({e}); preferences are read-only in this window.",
        "Einstellungen konnten nicht gesperrt werden ({e}); Einstellungen sind in diesem Fenster schreibgeschützt.",
    ),
    ("Couldn't save settings: {e}", "Einstellungen konnten nicht gespeichert werden: {e}"),
    ("Boxed text", "Kästchentext"),
    ("Fill & Sign: boxed text", "Ausfüllen und unterschreiben: Kästchentext"),
    ("Box spacing", "Kästchenabstand"),
    ("Drag to match box width", "Ziehen, um die Kästchenbreite anzupassen"),
    ("Type boxed text", "Text für Kästchen eingeben"),
    ("Narrower boxes", "Kästchen schmaler"),
    ("Wider boxes", "Kästchen breiter"),
    ("Place boxed text", "Kästchentext übernehmen"),
    ("Straighten scan", "Scan begradigen"),
    ("Straighten skewed pages", "Schiefe Seiten begradigen"),
    ("Straightening scans… image {d} of {t}", "Scans werden begradigt… Bild {d} von {t}"),
    ("No scanned pages needed straightening.", "Keine gescannten Seiten mussten begradigt werden."),
    ("Straightening the scanned pages was cancelled", "Das Begradigen der gescannten Seiten wurde abgebrochen"),
    ("Couldn't straighten the scanned pages", "Die gescannten Seiten konnten nicht begradigt werden"),
    ("it is already straight", "es ist bereits gerade"),
    ("it is too small to measure skew reliably", "es ist zu klein, um die Schieflage zuverlässig zu messen"),
    ("no reliable skew angle could be measured", "es konnte kein zuverlässiger Winkel gemessen werden"),
    ("its skew exceeds the ±8° straightening limit", "die Schieflage überschreitet die Grenze von ±8°"),
    ("straightening it would clip content near the edges", "das Begradigen würde Inhalte am Rand abschneiden"),
    ("it has a soft mask, which straightening would misalign", "es hat eine weiche Maske, die durch das Begradigen verschoben würde"),
    ("it has an explicit image mask, which straightening would misalign", "es hat eine Bildmaske, die durch das Begradigen verschoben würde"),
    (
        "its page already has a text layer (such as OCR text), which straightening would misalign",
        "die Seite hat bereits eine Textebene (z. B. OCR-Text), die durch das Begradigen verschoben würde",
    ),
    (
        "its page already has form fields, links or annotations, which straightening would misalign",
        "die Seite hat bereits Formularfelder, Links oder Anmerkungen, die durch das Begradigen verschoben würden",
    ),
    (
        "the page's scan is split into multiple images, so straightening one part alone would distort the page",
        "der Scan der Seite besteht aus mehreren Teilbildern, die nicht einzeln begradigt werden können",
    ),
    (
        "it is a partial strip of a page or stretched, so straightening it alone would distort the page",
        "es ist nur ein Streifen einer Seite oder verzerrt, sodass das Begradigen die Seite verzerren würde",
    ),
    (
        "it is cropped or clipped on the page, so straightening could move content outside the visible area",
        "es ist auf der Seite beschnitten, sodass das Begradigen Inhalte aus dem sichtbaren Bereich verschieben könnte",
    ),
    ("it is shared with another page that was not selected", "es wird von einer anderen, nicht ausgewählten Seite mitverwendet"),
    (
        "it is reused elsewhere in the document, where straightening would change another placement",
        "es wird an anderer Stelle im Dokument wiederverwendet, sodass das Begradigen eine andere Platzierung verändern würde",
    ),
    (
        "it is black and white, which only Despeckle or Straighten changes, and both are off",
        "es ist schwarz-weiß, was nur Entflecken oder Begradigen ändert, und beides ist aus",
    ),
    ("it is already clean: nothing changes at these settings", "es ist bereits sauber: Mit diesen Einstellungen ändert sich nichts"),
    (
        "it is drawn inside grouped artwork (a form XObject), which can't be cleaned up yet",
        "es liegt in einer gruppierten Grafik (Form-XObject), die noch nicht bereinigt werden kann",
    ),
    (
        "it is stored inside the page's resources rather than as an object of its own",
        "es ist direkt in den Seitenressourcen statt als eigenes Objekt gespeichert",
    ),
    ("it has a colour-key mask, which cleaning would change", "es hat eine Farbschlüssel-Maske, die durch die Bereinigung verändert würde"),
    ("it is not an image", "es ist kein Bild"),
    ("its samples don't match its size", "seine Bilddaten passen nicht zu seiner Größe"),
    ("it could not be written back", "es konnte nicht zurückgeschrieben werden"),
    (
        "the document changed while its scans were being cleaned up; nothing was changed, try again",
        "Das Dokument wurde während der Scan-Bereinigung geändert; nichts wurde übernommen, bitte versuche es erneut",
    ),
    ("cleaning up the scans failed unexpectedly ({m})", "Die Scan-Bereinigung ist unerwartet fehlgeschlagen ({m})"),
    ("Add freehand highlight", "Freihand-Hervorhebung hinzufügen"),
    ("Another form script is active; this click was not run", "Ein anderes Formularskript läuft noch; dieser Klick wurde nicht ausgeführt"),
    ("The form script timed out; its result was discarded", "Zeitüberschreitung beim Formularskript; das Ergebnis wurde verworfen"),
    ("The form script stopped unexpectedly", "Das Formularskript wurde unerwartet beendet"),
    ("The selected image field identity is invalid", "Die ausgewählte Bildfeld-Kennung ist ungültig"),
    (
        "The document changed while choosing the image; the picture was not applied",
        "Das Dokument wurde während der Bildauswahl geändert; das Bild wurde nicht eingefügt",
    ),
    ("the clipboard image is empty, malformed or exceeds size limits", "Das Bild in der Zwischenablage ist leer, beschädigt oder zu groß"),
    ("Couldn't read {path}: {e}", "{path} konnte nicht gelesen werden: {e}"),
    ("TrueType / OpenType font", "TrueType- / OpenType-Schriftart"),
    ("Price * Quantity", "Preis * Menge"),
    (
        "This document has unsaved changes over 256 MiB. Save it first before opening it in a new window.",
        "Dieses Dokument hat ungespeicherte Änderungen über 256 MiB. Speichere es zuerst, bevor du es in einem neuen Fenster öffnest.",
    ),
    (
        "Comments are currently hidden and will not be included in the copy. Your own Fill & Sign entries remain included.",
        "Kommentare sind derzeit ausgeblendet und werden nicht in die Kopie übernommen. Eigene Einträge aus „Ausfüllen & Unterschreiben“ bleiben enthalten.",
    ),
    ("document handoff worker stopped unexpectedly", "Der Hintergrundprozess für die Dokumentübergabe wurde unerwartet beendet"),
    ("New windows are not available in the web version", "Neue Fenster sind in der Webversion nicht verfügbar"),
    ("couldn't prepare document handoff: {e}", "Dokumentübergabe konnte nicht vorbereitet werden: {e}"),
    ("couldn't start document handoff worker: {e}", "Hintergrundprozess für die Dokumentübergabe konnte nicht gestartet werden: {e}"),
    ("couldn't find the application executable: {e}", "Programmdatei konnte nicht gefunden werden: {e}"),
    (
        "Print as image exceeded the {limit} MiB memory limit (about {pages} pages fit at this DPI). Choose a lower DPI or a smaller page range.",
        "Als Bild drucken überschreitet das Speicherlimit von {limit} MiB (bei dieser Auflösung passen etwa {pages} Seiten). Wähle eine niedrigere Auflösung (DPI) oder einen kleineren Seitenbereich.",
    ),
    (
        "Print as image exceeded the {limit} MiB memory limit on page {page}. Choose a lower DPI or a smaller page range.",
        "Als Bild drucken hat das Speicherlimit von {limit} MiB auf Seite {page} überschritten. Wähle eine niedrigere Auflösung (DPI) oder einen kleineren Seitenbereich.",
    ),
    (
        "Enhancing scans exceeded the {limit} MiB memory limit on page {page}. Choose a smaller page range.",
        "Die Scan-Bereinigung hat das Speicherlimit von {limit} MiB auf Seite {page} überschritten. Wähle einen kleineren Seitenbereich.",
    ),
    ("not enough memory to straighten this image", "nicht genug Speicher, um dieses Bild zu begradigen"),
    ("Older edit history steps were discarded to save memory.", "Ältere Schritte im Bearbeitungsverlauf wurden verworfen, um Speicher zu sparen."),
    (
        "Could not filter hidden comments on every page while preserving Fill & Sign entries. Show comments before exporting.",
        "Ausgeblendete Kommentare konnten nicht auf allen Seiten gefiltert werden. Blende Kommentare vor dem Export ein.",
    ),
    (
        "Could not finish moving this document to a new window. Please try again from the original window.",
        "Das Verschieben dieses Dokuments in ein neues Fenster konnte nicht abgeschlossen werden. Bitte versuche es im ursprünglichen Fenster erneut.",
    ),
    ("Could not encode the page image: {e}", "Das Seitenbild konnte nicht erstellt werden: {e}"),
    ("Could not write the non-editable PDF: {e}", "Das nicht bearbeitbare PDF konnte nicht gespeichert werden: {e}"),
    (
        "Automatically straightens slightly tilted scanned pages (±8°) in place. Pages with recognized text (OCR), comments, form fields or links are skipped automatically.",
        "Richtet leicht schiefe gescannte Seiten (±8°) direkt aus. Seiten mit erkanntem Text (OCR), Kommentaren, Formularfeldern oder Links werden automatisch übersprungen.",
    ),
    (
        "Note: straightening skips pages that already have recognized text (OCR), comments, form fields or links.",
        "Hinweis: Beim Begradigen werden Seiten mit erkanntem Text (OCR), Kommentaren, Formularfeldern oder Links übersprungen.",
    ),
    (
        "Scans in some special formats (such as fax scans) are skipped automatically. Modified JPEG scans are re-encoded at slightly reduced quality.",
        "Scans in einigen Sonderformaten (z. B. Fax-Scans) werden automatisch übersprungen. Bearbeitete JPEG-Scans werden mit leicht verringerter Qualität neu gespeichert.",
    ),
];

/// This fork's German for plural wordings ([`trn`]) no catalog has as a plural: the English
/// singular and plural, then the German ones.
const LOCAL_DE_PLURAL: &[(&str, &str, &str, &str)] = &[
    (
        "This document contains {n} interactive form field.",
        "This document contains {n} interactive form fields.",
        "Dieses Dokument enthält {n} interaktives Formularfeld.",
        "Dieses Dokument enthält {n} interaktive Formularfelder.",
    ),
    (
        "Straightened the scan on {n} page.",
        "Straightened the scans on {n} pages.",
        "Der Scan auf {n} Seite wurde begradigt.",
        "Die Scans auf {n} Seiten wurden begradigt.",
    ),
    ("then {n} more action", "then {n} more actions", "dann {n} weitere Aktion", "dann {n} weitere Aktionen"),
    ("{n} match", "{n} matches", "{n} Treffer", "{n} Treffer"),
    (
        "{n} pasted bookmark points past the last page of this document and has no destination.",
        "{n} pasted bookmarks point past the last page of this document and have no destination.",
        "{n} eingefügtes Lesezeichen verweist hinter die letzte Seite dieses Dokuments und hat kein Ziel.",
        "{n} eingefügte Lesezeichen verweisen hinter die letzte Seite dieses Dokuments und haben kein Ziel.",
    ),
    (
        "{n} more message from the form's scripts was left out.",
        "{n} more messages from the form's scripts were left out.",
        "{n} weitere Meldung der Formularskripte wurde ausgelassen.",
        "{n} weitere Meldungen der Formularskripte wurden ausgelassen.",
    ),
];

/// This fork's own translation of `s`, for a string the catalogs returned untranslated.
fn local(lang: Lang, s: &str) -> Option<&'static str> {
    let table = match lang.code() {
        "de" => LOCAL_DE,
        "pl" => LOCAL_PL,
        _ => return None,
    };
    table.iter().find(|(english, _)| *english == s).map(|(_, said)| *said)
}

/// Polish for wordings this fork changed where the shared catalog still translates only the
/// earlier wording, so the Polish interface doesn't fall back to English for them.
const LOCAL_PL: &[(&str, &str)] =
    &[("Has JavaScript actions", "Zawiera akcje JavaScript"), ("mPDF modifications: {author}", "Modyfikacje mPDF: {author}")];

/// How the layers below say their own sentences in the current language.
///
/// The checker, the preflight profiles and the signature panel hand over a whole English wording
/// — holes and all — and the document's own words apart from it, so this is all they need of us:
/// `f.said(&i18n::words)` says the sentence here, and `in_english` says it in English. An unknown
/// wording comes back as it stands, which is the English, so a catalog that is missing one is a
/// sentence in English rather than a gap.
pub fn words(wording: &str) -> String {
    t(wording).to_owned()
}

/// Like [`tr`], for an English string that needs a disambiguating `context`.
pub fn tr_ctx<'a>(lang: Lang, context: &str, s: &'a str) -> &'a str {
    let said = named(lang.i18n().tc(lang.lang, context, s));
    // This fork's own wording for a context the shared catalogs don't have.
    if let Some(own) = local_ctx(lang, context, s)
        && said == tr(lang, s)
    {
        return own;
    }
    said
}

/// This fork's German for an English string in a `context` of its own, which reads differently
/// from the string's usual German.
const LOCAL_DE_CTX: &[(&str, &str, &str)] = &[
    // Klassisch's View menu, by the name long-time users of classic editors know it.
    ("classic menu", "View", "Anzeige"),
    // Country code placeholder in the self-signed certificate dialog.
    ("country code placeholder", "US", "DE"),
];

/// [`LOCAL_DE_CTX`] for `lang`.
fn local_ctx(lang: Lang, context: &str, s: &str) -> Option<&'static str> {
    if lang.code() != "de" {
        return None;
    }
    LOCAL_DE_CTX.iter().find(|(c, english, _)| *c == context && *english == s).map(|(.., said)| *said)
}

/// A string keyed by its command id, falling back to the translation of the English `label`. Only
/// PdfCraft's own `@id` rows count ([`own_id`]).
pub fn tr_id<'a>(lang: Lang, id: &str, label: &'a str) -> &'a str {
    if own_id(lang, id, label) { named(lang.i18n().tid(lang.lang, id, label)) } else { tr(lang, label) }
}

/// Whether `lang` has PdfCraft's own `@id` row for `id` ([`Lang::has_own`]: command ids are each
/// app's own) and it keeps the `{placeholders}` and trailing `…` of the English `label`. craft-i18n
/// can't check that, because an `@id` row's source is the id, so a row that doesn't is skipped
/// here and the label's translation shows instead.
fn own_id(lang: Lang, id: &str, label: &str) -> bool {
    lang.has_own("@id", id) && lang.i18n().get(lang.lang, "@id", id).is_some_and(|translated| same_shape(translated, label))
}

/// Whether `translated` has the `{placeholders}` (in any order) and the trailing `…` of `english`,
/// the check craft-i18n makes on every row whose source is English text, and no `{` left open or
/// `}` without its `{`.
fn same_shape(translated: &str, english: &str) -> bool {
    let placeholders = |text: &str| -> Option<Vec<String>> {
        let mut names = text.split('{').skip(1).map(|p| p.split_once('}').map(|(name, _)| name.to_owned())).collect::<Option<Vec<_>>>()?;
        if text.matches('}').count() != names.len() {
            return None;
        }
        names.sort_unstable();
        Some(names)
    };
    translated.ends_with('…') == english.ends_with('…') && placeholders(translated).is_some_and(|names| Some(names) == placeholders(english))
}

/// Fill `{name}` placeholders in one pass. Unknown placeholders are left as written, and inserted
/// values are never read as templates again, so a file name containing `{n}` stays intact. Unlike
/// the crate's `fmt` it adds no bidi isolates: the egui fork orders each run for display.
pub fn fmt(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, after_open)) = rest.split_once('{') {
        out.push_str(before);
        let Some((name, after_close)) = after_open.split_once('}') else {
            out.push('{');
            out.push_str(after_open);
            return out;
        };
        match args.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
        rest = after_close;
    }
    out.push_str(rest);
    out
}

/// A generated history label (the action part of "Undo …") in the current language. Captured
/// values (file and field names) are inserted as they are; unknown labels are looked up whole.
pub fn action_label(text: &str) -> String {
    for (prefix, template) in [
        ("Insert pages from ", "Insert pages from {name}"),
        ("Fill in ", "Fill in {name}"),
        ("Set the image of ", "Set the image of {name}"),
        ("Edit script of ", "Edit script of {name}"),
        ("Import ", "Import {name}"),
    ] {
        if let Some(value) = text.strip_prefix(prefix) {
            return fmt(t(template), &[("name", value)]);
        }
    }
    if let Some(key) = text.strip_prefix("Change ")
        && ["Title", "Author", "Subject", "Keywords", "Creator", "Producer"].contains(&key)
    {
        return fmt(t("Change {key}"), &[("key", t(key))]);
    }
    if let Some(n) = text.strip_prefix("Delete ").and_then(|rest| rest.strip_suffix(" fields")).and_then(|n| n.parse::<u64>().ok()) {
        return trn(current(), n, "Delete {n} field", "Delete {n} fields");
    }
    t(text).to_owned()
}

/// A history label in the current language, out of the engine's own two parts: the wording is
/// looked up whole and the document's own word goes into its `{}` afterwards, so a file or field
/// name is never read as part of the wording. This is exact where [`action_label`] has to guess
/// from the English text, and is what the engine's own labels go through.
pub fn edit_label(label: &pdfcraft_engine::Label) -> String {
    // A batch's wording is only the hole: it carries its name as text, which from below L7 is one
    // of `BATCH_LABELS` and so is looked up too.
    if let Some(name) = label.value.as_deref().filter(|_| label.wording == "{batch}") {
        return t(name).to_owned();
    }
    label.said(t(label.wording))
}

/// A command label such as "Undo Insert pages from a.pdf" in the current language. A catalog
/// whose word order doesn't put the verb first translates "Undo {action}" and "Redo {action}"
/// as whole phrases, both of them; otherwise the translated verb goes before the action. (The
/// shared catalog has "Undo {action}" without "Redo {action}" in some languages, where one phrase
/// alone would word Undo and Redo differently.)
pub fn command_label(text: &str) -> String {
    for (prefix, template) in [("Undo", "Undo {action}"), ("Redo", "Redo {action}")] {
        if let Some(action) = text.strip_prefix(prefix).and_then(|tail| tail.strip_prefix(' ')) {
            let action = action_label(action);
            if has(current(), "Undo {action}") && has(current(), "Redo {action}") {
                return fmt(t(template), &[("action", &action)]);
            }
            return format!("{} {action}", t(prefix));
        }
    }
    t(text).to_owned()
}

/// A registered command's menu label: its `@id` entry in PdfCraft's own catalog if there is one
/// that keeps the label's shape ([`own_id`]), otherwise [`command_label`] of the current English
/// label.
pub fn menu_label(id: &str, label: &str) -> String {
    let lang = current();
    match own_id(lang, id, label).then(|| lang.i18n().get(lang.lang, "@id", id)).flatten() {
        Some(translated) => named(translated).to_owned(),
        None => command_label(label),
    }
}

/// A plural-aware message: `one`/`other` are the English forms (with `{n}` where the count goes).
/// The form is the language's CLDR category; `{n}` is written in `0`–`9` without grouping or
/// isolate marks, as PdfCraft always has.
pub fn trn(lang: Lang, n: u64, one: &str, other: &str) -> String {
    let count = n.to_string();
    let mut said = lang.i18n().trn_plain(lang.lang, n, one, other);
    let english = if n == 1 { one } else { other };
    if lang != Lang::EN && said == english.replace("{n}", &count) {
        // No catalog has the wording as a plural: this fork's German, else the plain sentence a
        // catalog has for its plural form, which is what the interface said before it counted.
        let local = LOCAL_DE_PLURAL.iter().find(|row| lang.code() == "de" && row.0 == one && row.1 == other);
        match local {
            Some((.., de_one, de_other)) => said = (if n == 1 { de_one } else { de_other }).replace("{n}", &count),
            None if tr(lang, other) != other => said = tr(lang, other).replace("{n}", &count),
            None => {}
        }
    }
    // The wording with only its count filled in, so renaming it changes no one's data.
    match BRAND.get() {
        Some(brand) if brand.name != ORIGINAL_NAME && said.contains(ORIGINAL_NAME) => said.replace(ORIGINAL_NAME, brand.name),
        _ => said,
    }
}

/// `name` lowercased with the Latin accents that occur in language names folded away, so a
/// byte-wise sort reads alphabetically. Other scripts are left as they are.
fn name_sort_key(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è'..='ë' | 'ē' | 'ě' | 'ę' | 'ế' | 'ệ' => 'e',
            'ì'..='ï' | 'ī' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ő' => 'o',
            'ś' | 'š' => 's',
            'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            c => c,
        })
        .collect()
}

/// A language's name in English, by code: the interface languages and every date language
/// (`pdfcraft_engine::dates::DATE_LANGUAGES`), whose pickers show it when the build's fonts cannot
/// draw the native name.
pub fn english_language_name(code: &str) -> &str {
    match code {
        "en" => "English",
        "ja" => "Japanese",
        "zh-hans" => "Simplified Chinese",
        "zh-hant" => "Traditional Chinese",
        "cs" => "Czech",
        "pt-br" => "Portuguese (Brazil)",
        "de" => "German",
        "es" => "Spanish",
        "fr" => "French",
        "ru" => "Russian",
        "kk" => "Kazakh",
        "bg" => "Bulgarian",
        "te" => "Telugu",
        "hu" => "Hungarian",
        "uk" => "Ukrainian",
        "it" => "Italian",
        "ar" => "Arabic",
        "ckb" => "Central Kurdish",
        "fa" => "Persian",
        "pl" => "Polish",
        "sl" => "Slovenian",
        "bs" => "Bosnian",
        "el" => "Greek",
        "tr" => "Turkish",
        "lt" => "Lithuanian",
        "id" => "Indonesian",
        "vi" => "Vietnamese",
        "fi" => "Finnish",
        "nb" => "Norwegian Bokmål",
        "sq" => "Albanian",
        "th" => "Thai",
        "ca" => "Catalan",
        "ro" => "Romanian",
        "lo" => "Lao",
        "hi" => "Hindi",
        "ko" => "Korean",
        // Only reached if a language is added without an English name; the code still tells the
        // reader which entry it is.
        code => code,
    }
}

/// A test language whose PdfCraft catalog is `source` (catalog format), so tests of lookup code
/// don't depend on the embedded catalogs' wording. `code` picks the CLDR plural rules.
#[cfg(test)]
pub(crate) fn fixture_lang(code: &'static str, source: &'static str) -> Lang {
    let embedded: &'static craft_i18n::Embedded = Box::leak(Box::new([(code, "", source)]));
    let (i18n, _) = I18n::new(embedded, &[code]);
    let i18n: &'static I18n = Box::leak(Box::new(i18n));
    let lang = i18n.from_code(code).unwrap_or(craft_i18n::Lang::EN);
    Lang { lang, catalogs: Some(i18n) }
}

/// For a test that needs the embedded catalogs: `false`, with a note, when none were embedded
/// (`CRAFT_I18N_DIR` unset), so the test can skip; the interface is then English only.
#[cfg(test)]
pub(crate) fn needs_catalogs() -> bool {
    if !catalogs_embedded() {
        eprintln!("skipped: built without craft-i18n (set CRAFT_I18N_DIR to a craft-i18n checkout); the interface is English only");
    }
    catalogs_embedded()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod picker_order_tests {
    use super::*;

    #[test]
    fn picker_lists_english_first_then_names_alphabetically() {
        let order = Lang::for_picker();
        assert_eq!(order.first().map(|l| l.code()), Some(Lang::EN.code()));
        assert_eq!(order.len(), Lang::all().count());
        let keys: Vec<String> = order[1..].iter().map(|l| name_sort_key(l.name())).collect();
        assert!(keys.windows(2).all(|w| w[0] <= w[1]), "{keys:?}");
        assert_eq!(name_sort_key("Čeština"), "cestina");
        assert_eq!(name_sort_key("Türkçe"), "turkce");
    }
}
