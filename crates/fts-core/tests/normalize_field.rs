use fts_core::field::{fnv1a64, Field};
use fts_core::normalize::fold;

#[test]
fn fold_strips_accents_and_lowercases() {
    assert_eq!(fold("Ärger"), "arger");
    assert_eq!(fold("Crème Brûlée"), "creme brulee");
}

#[test]
fn fold_preserves_japanese_dakuten() {
    // か + combining dakuten composes to が; the mark must not be stripped.
    assert_eq!(fold("か\u{3099}"), "が");
    assert_eq!(fold("が"), "が");
    assert_ne!(fold("が"), fold("か"));
}

#[test]
fn header_names_map_case_insensitively() {
    assert_eq!(Field::from_header("Subject"), Field::Subject);
    assert_eq!(Field::from_header("MESSAGE-ID"), Field::MessageId);
    assert_eq!(Field::from_header("X-Spam-Flag"), Field::Header("x-spam-flag".into()));
}

#[test]
fn field_prefixes() {
    assert_eq!(Field::Subject.prefix(), "S");
    assert_eq!(Field::From.prefix(), "A");
    assert_eq!(Field::To.prefix(), "T");
    assert_eq!(Field::Cc.prefix(), "C");
    assert_eq!(Field::Bcc.prefix(), "D");
    assert_eq!(Field::MessageId.prefix(), "M");
    assert_eq!(Field::ListId.prefix(), "L");
    assert_eq!(Field::Body.prefix(), "B");
    assert_eq!(Field::Header("x-spam-flag".into()).prefix(), "h7dc041f0");
}

#[test]
fn fnv1a64_known_values() {
    assert_eq!(fnv1a64(""), 0xcbf29ce484222325);
    assert_eq!(fnv1a64("a"), 0xaf63dc4c8601ec8c);
}
