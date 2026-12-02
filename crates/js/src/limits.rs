//! Caps on what one script run may hand back: messages, console lines, requests and their text.

/// Most requests one run may produce.
pub const MAX_EFFECTS: usize = 10_000;

/// Most message boxes one run may show.
pub const MAX_ALERTS: usize = 100;

/// Most console lines one run may print.
pub const MAX_CONSOLE: usize = 1_000;

/// Longest message or console line kept, in characters.
pub(crate) const MAX_LINE: usize = 4_096;

/// Most bytes of text one run may hand back or write: messages, console lines, URLs, names
/// and the values it sets. Past it, more are left out and noted.
pub(crate) const MAX_PAYLOAD: usize = 32 << 20;

/// `m` cut to [`MAX_LINE`] characters.
pub(crate) fn clip(m: String) -> String {
    match m.char_indices().nth(MAX_LINE) {
        Some((at, _)) => format!("{}…", m.get(..at).unwrap_or_default()),
        None => m,
    }
}
