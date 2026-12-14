use fts_core::doc::{DocBuilder, MAX_DOC_BYTES};

#[test]
fn appends_merge_per_prefix() {
    let mut d = DocBuilder::new(7);
    assert!(d.append("B", "foo"));
    assert!(d.append("B", "bar"));
    assert!(d.append("S", "subject"));
    let parts = d.finish();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], ("B".to_string(), "foobar".to_string()));
    assert_eq!(parts[1], ("S".to_string(), "subject".to_string()));
}

#[test]
fn empty_append_creates_no_entry() {
    let mut d = DocBuilder::new(1);
    assert!(d.append("B", ""));
    assert!(d.finish().is_empty());
}

#[test]
fn rejects_text_beyond_cap() {
    let mut d = DocBuilder::new(1);
    let big = "x".repeat(MAX_DOC_BYTES + 1);
    assert!(!d.append("B", &big));
    assert!(d.finish().is_empty());
}

#[test]
fn cap_counts_across_prefixes() {
    let mut d = DocBuilder::new(1);
    let half = "y".repeat(MAX_DOC_BYTES / 2 + 1);
    assert!(d.append("B", &half));
    assert!(!d.append("S", &half));
    let parts = d.finish();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].0, "B");
}
