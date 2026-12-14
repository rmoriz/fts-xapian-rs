use fts_core::doc::MAX_DOC_BYTES;
use fts_core::field::Field;
use fts_core::index::IndexError;
use fts_core::session::{Part, UpdateSession, Writer};
use fts_core::state::State;
use fts_core::search::SearchConfig;
use tempfile::tempdir;

const G: &str = "0123456789abcdef0123456789abcdef";

struct FakeWriter {
    docs: Vec<(u32, Vec<(String, String)>)>,
    commits: usize,
    fail_commit: bool,
}

impl FakeWriter {
    fn new() -> Self {
        Self { docs: Vec::new(), commits: 0, fail_commit: false }
    }
}

impl Writer for FakeWriter {
    fn replace_document(&mut self, uid: u32, parts: &[(String, String)]) -> Result<(), IndexError> {
        self.docs.push((uid, parts.to_vec()));
        Ok(())
    }
    fn commit(&mut self) -> Result<(), IndexError> {
        if self.fail_commit {
            return Err(IndexError::Io("commit failed".into()));
        }
        self.commits += 1;
        Ok(())
    }
}

fn session(cfg: SearchConfig) -> UpdateSession<FakeWriter> {
    UpdateSession::new(FakeWriter::new(), cfg, G.to_string())
}

fn body_part() -> Part<'static> {
    Part::Body { content_type: "text/plain", disposition: None, binary: false }
}

#[test]
fn flush_writes_docs_commits_and_advances_watermark() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    s.append(&body_part(), b"foo");
    s.finish_doc();
    s.begin_doc(2);
    s.append(&body_part(), b"bar");
    s.finish_doc();
    s.flush(&mut st).unwrap();
    assert_eq!(s.writer().docs.len(), 2);
    assert_eq!(s.writer().commits, 1);
    assert_eq!(s.writer().docs[0].0, 1);
    assert_eq!(s.writer().docs[0].1, vec![("B".to_string(), "foo".to_string())]);
    assert_eq!(st.last_indexed_uid(G).unwrap(), 2);
}

#[test]
fn known_headers_use_field_prefix_unknown_headers_hash_prefix() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let cfg = SearchConfig { index_unknown_headers: true, ..SearchConfig::default() };
    let mut s = session(cfg);
    s.begin_doc(5);
    s.begin_header_part("X-Spam-Flag");
    s.append(&Part::Header { name: "X-Spam-Flag" }, b"YES");
    s.begin_header_part("Subject");
    s.append(&Part::Header { name: "Subject" }, b"Rechnung");
    s.begin_header_part("Content-Type");
    s.append(&Part::MimeHeader { name: "Content-Type" }, b"text/plain");
    s.finish_doc();
    s.flush(&mut st).unwrap();
    let parts = &s.writer().docs[0].1;
    let get = |p: &str| parts.iter().find(|(k, _)| k == p).map(|(_, v)| v.as_str());
    assert_eq!(get(&Field::from_header("x-spam-flag").prefix()), Some("yes"));
    assert_eq!(get("S"), Some("rechnung"));
    // Combined text field: all header names/values incl. MIME headers.
    let x = get("X").expect("combined text field");
    for word in ["x-spam-flag", "yes", "subject", "rechnung", "content-type", "text", "plain"] {
        assert!(x.contains(word), "missing {word} in {x:?}");
    }

    // Default config: unknown headers still go into the combined text field
    // for SEARCH TEXT, but not into their own hash-prefixed field.
    let dir2 = tempdir().unwrap();
    let mut st2 = State::open(&dir2.path().join("state.db")).unwrap();
    let mut s2 = session(SearchConfig::default());
    s2.begin_doc(1);
    assert!(s2.want(&Part::Header { name: "X-Spam-Flag" }));
    s2.begin_header_part("X-Spam-Flag");
    s2.append(&Part::Header { name: "X-Spam-Flag" }, b"YES");
    s2.begin_header_part("Subject");
    s2.append(&Part::Header { name: "Subject" }, b"Rechnung");
    s2.finish_doc();
    s2.flush(&mut st2).unwrap();
    let parts2 = &s2.writer().docs[0].1;
    let get2 = |p: &str| parts2.iter().find(|(k, _)| k == p).map(|(_, v)| v.as_str());
    assert_eq!(get2("S"), Some("rechnung"));
    assert_eq!(get2(&Field::from_header("x-spam-flag").prefix()), None);
    let x2 = get2("X").expect("combined text field");
    assert!(x2.contains("x-spam-flag") && x2.contains("yes") && x2.contains("subject") && x2.contains("rechnung"));
}

#[test]
fn expunge_is_enqueued_on_flush() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.expunge(9);
    s.flush(&mut st).unwrap();
    assert_eq!(st.take_expunges(G, 10).unwrap(), vec![9]);
}

#[test]
fn reindexed_uid_is_not_enqueued_as_expunge() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.expunge(4);
    s.begin_doc(4);
    s.append(&body_part(), b"wieder da");
    s.finish_doc();
    s.flush(&mut st).unwrap();
    assert!(st.take_expunges(G, 10).unwrap().is_empty());
}

#[test]
fn commit_failure_leaves_state_untouched() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.writer_mut().fail_commit = true;
    s.begin_doc(1);
    s.append(&body_part(), b"foo");
    s.finish_doc();
    s.expunge(2);
    assert!(s.flush(&mut st).is_err());
    assert_eq!(st.last_indexed_uid(G).unwrap(), 0);
    assert!(st.take_expunges(G, 10).unwrap().is_empty());
}

#[test]
fn large_append_is_capped_without_panic() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    let big = vec![b'a'; MAX_DOC_BYTES + 1024];
    s.append(&body_part(), &big);
    s.finish_doc();
    s.flush(&mut st).unwrap();
    let text = &s.writer().docs[0].1[0].1;
    assert!(text.len() <= MAX_DOC_BYTES);
    assert!(!text.is_empty());
}

#[test]
fn invalid_utf8_does_not_panic() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    s.append(&body_part(), b"foo\xffbar");
    s.finish_doc();
    s.flush(&mut st).unwrap();
    let text = &s.writer().docs[0].1[0].1;
    assert!(text.contains("foo"));
    assert!(text.contains("bar"));
}

#[test]
fn want_matrix() {
    let s = session(SearchConfig::default());
    assert!(!s.want(&Part::Body { content_type: "text/plain", disposition: None, binary: true }));
    assert!(s.want(&body_part()));
    assert!(s.want(&Part::Body { content_type: "text/html", disposition: None, binary: false }));
    assert!(!s.want(&Part::Body { content_type: "application/pdf", disposition: None, binary: false }));
    assert!(s.want(&Part::Body { content_type: "application/pdf", disposition: Some("attachment; filename=x.pdf"), binary: false }));
    // header names/values always feed the combined TEXT field
    assert!(s.want(&Part::Header { name: "X-Whatever" }));
    assert!(s.want(&Part::Header { name: "Subject" }));
    assert!(s.want(&Part::MimeHeader { name: "Content-Type" }));

    let cfg = SearchConfig { index_unknown_headers: true, ..SearchConfig::default() };
    let s2 = session(cfg);
    assert!(s2.want(&Part::Header { name: "Subject" }));
    assert!(s2.want(&Part::Header { name: "X-Whatever" }));
}

#[test]
fn unfold_and_lowercase_on_append() {
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    s.append(&body_part(), "ÄRGER".as_bytes());
    s.finish_doc();
    let mut st = State::open(&tempdir().unwrap().path().join("s.db")).unwrap();
    s.flush(&mut st).unwrap();
    assert_eq!(s.writer().docs[0].1[0].1, "arger");
}

#[test]
fn flush_finishes_open_doc() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    s.append(&body_part(), b"offen");
    // no explicit finish_doc(): flush must close the open document itself
    s.flush(&mut st).unwrap();
    assert_eq!(s.writer().docs.len(), 1);
    assert_eq!(s.writer().docs[0].0, 1);
    assert_eq!(st.last_indexed_uid(G).unwrap(), 1);
}

#[test]
fn distinct_parts_are_separated_but_chunks_of_one_part_are_not() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    // two chunks of the same part stay contiguous ("foo"+"bar" -> "foobar")
    s.append(&body_part(), b"foo");
    s.append(&body_part(), b"bar");
    // a new part must not merge into the previous text
    s.begin_part();
    s.append(&body_part(), b"baz");
    s.finish_doc();
    s.flush(&mut st).unwrap();
    assert_eq!(s.writer().docs[0].1[0].1, "foobar baz");
}

#[test]
fn message_rfc822_bodies_are_indexed() {
    let s = session(SearchConfig::default());
    assert!(s.want(&Part::Body {
        content_type: "message/rfc822",
        disposition: None,
        binary: false
    }));
}

#[test]
fn cap_exceeded_is_reported() {
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    s.append(&body_part(), b"klein");
    assert!(!s.cap_exceeded());
    let big = vec![b'a'; MAX_DOC_BYTES + 1024];
    s.append(&body_part(), &big);
    assert!(s.cap_exceeded());
}

#[test]
fn multibyte_text_across_chunks_is_not_corrupted() {
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    s.append(&body_part(), "Är".as_bytes());
    s.append(&body_part(), "ger mit Rechnung".as_bytes());
    s.finish_doc();
    let mut st = State::open(&tempdir().unwrap().path().join("s.db")).unwrap();
    s.flush(&mut st).unwrap();
    let text = &s.writer().docs[0].1[0].1;
    assert_eq!(text, "arger mit rechnung");
    assert!(!text.contains('\u{FFFD}'));
}

#[test]
fn large_multibyte_append_splits_on_char_boundaries() {
    let mut s = session(SearchConfig::default());
    s.begin_doc(1);
    // "か" stays 3 bytes after fold, so the 64 KiB chunk boundary falls inside a character.
    let text = format!("{}rechnung", "か".repeat(30_000));
    s.append(&body_part(), text.as_bytes());
    s.finish_doc();
    let mut st = State::open(&tempdir().unwrap().path().join("s.db")).unwrap();
    s.flush(&mut st).unwrap();
    let got = &s.writer().docs[0].1[0].1;
    assert!(got.len() > 65_536);
    assert!(got.ends_with("rechnung"));
    assert!(!got.contains('\u{FFFD}'));
    assert!(!s.cap_exceeded());
}

#[test]
fn session_budget_triggers_early_flush_without_losing_open_doc() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let mut cfg = SearchConfig::default();
    assert_eq!(cfg.session_max_bytes, 128 * 1024 * 1024);
    cfg.session_max_bytes = 10;
    let mut s = UpdateSession::new(FakeWriter::new(), cfg, G.to_string());
    s.begin_doc(1);
    s.append(&body_part(), b"123456");
    s.finish_doc();
    assert_eq!(s.buffered_bytes(), 6);
    assert!(!s.budget_exceeded());
    s.begin_doc(2);
    s.append(&body_part(), b"abcdef");
    s.finish_doc();
    assert_eq!(s.buffered_bytes(), 12);
    assert!(s.budget_exceeded());
    // Open document 3 is not finished yet and must survive the early flush.
    s.begin_doc(3);
    s.append(&body_part(), b"xyz");
    assert!(s.flush_if_over_budget(&mut st).unwrap());
    assert_eq!(s.writer().commits, 1);
    assert_eq!(s.writer().docs.len(), 2);
    assert_eq!(st.last_indexed_uid(G).unwrap(), 2);
    assert_eq!(s.buffered_bytes(), 0);
    assert!(!s.flush_if_over_budget(&mut st).unwrap());
    assert_eq!(s.writer().commits, 1);
    // Finishing the session commits the remaining open document.
    s.flush(&mut st).unwrap();
    assert_eq!(s.writer().commits, 2);
    assert_eq!(s.writer().docs.len(), 3);
    assert_eq!(s.writer().docs[2], (3, vec![("B".to_string(), "xyz".to_string())]));
    assert_eq!(st.last_indexed_uid(G).unwrap(), 3);
}

struct BatchWriter {
    batches: Vec<(Vec<u32>, usize)>,
    commits: usize,
}

impl Writer for BatchWriter {
    fn replace_document(&mut self, _uid: u32, _parts: &[(String, String)]) -> Result<(), IndexError> {
        panic!("flush must pass the whole batch via replace_documents");
    }

    fn replace_documents(
        &mut self,
        docs: &[(u32, Vec<(String, String)>)],
        workers: usize,
    ) -> Result<Vec<u32>, IndexError> {
        let uids: Vec<u32> = docs.iter().map(|(uid, _)| *uid).collect();
        self.batches.push((uids.clone(), workers));
        Ok(uids)
    }

    fn commit(&mut self) -> Result<(), IndexError> {
        self.commits += 1;
        Ok(())
    }
}

#[test]
fn flush_hands_batch_to_writer_with_resolved_threads() {
    let dir = tempdir().unwrap();
    let mut st = State::open(&dir.path().join("state.db")).unwrap();
    let cfg = SearchConfig { index_threads: 4, ..SearchConfig::default() };
    let mut s = UpdateSession::new(BatchWriter { batches: Vec::new(), commits: 0 }, cfg, G.to_string());
    s.begin_doc(1);
    s.append(&body_part(), b"eins");
    s.finish_doc();
    s.begin_doc(2);
    s.append(&body_part(), b"zwei");
    s.finish_doc();
    s.flush(&mut st).unwrap();
    assert_eq!(s.writer().batches.len(), 1);
    assert_eq!(s.writer().batches[0], (vec![1, 2], 4));
    assert_eq!(s.writer().commits, 1);
    assert_eq!(st.last_indexed_uid(G).unwrap(), 2);
    assert!(fts_core::search::resolve_index_threads(0) >= 1);
    assert_eq!(fts_core::search::resolve_index_threads(3), 3);
}
