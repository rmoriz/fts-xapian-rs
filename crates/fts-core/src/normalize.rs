//! Text normalization shared by indexing and querying.

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// NFD, drop combining marks (except Japanese dakuten/handakuten), NFC,
/// lowercase.
pub fn fold(s: &str) -> String {
    let stripped: String = s
        .nfd()
        .filter(|c| !is_combining_mark(*c) || *c == '\u{3099}' || *c == '\u{309A}')
        .collect();
    stripped.nfc().collect::<String>().to_lowercase()
}
