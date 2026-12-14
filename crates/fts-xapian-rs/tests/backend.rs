use fts_core::search::{ArgKind, SearchArg, SearchConfig};
use fts_xapian_rs::backend::{Backend, UpdateCtx};
use tempfile::tempdir;

const G: &str = "0123456789abcdef0123456789abcdef";
const G2: &str = "fedcba9876543210fedcba9876543210";

fn backend(root: &std::path::Path) -> Backend {
    Backend::open(SearchConfig::default(), 0, root).unwrap()
}

fn body(v: &str) -> SearchArg {
    SearchArg { kind: ArgKind::Body, header: None, value: v.to_string(), negated: false }
}

fn index_mail(b: &mut Backend, guid: &str, uidvalidity: u32, uid: u32, text: &str) {
    let mut ctx = UpdateCtx::new(b as *mut Backend);
    ctx.set_mailbox(Some(guid), uidvalidity, false);
    let want = ctx.set_build_key(uid, 2, None, Some("text/plain"), None);
    assert!(want);
    ctx.build_more(text.as_bytes());
    assert!(ctx.deinit());
}

fn lookup(b: &mut Backend, guid: &str, uidvalidity: u32, args: &[SearchArg]) -> Vec<u32> {
    b.lookup(guid, uidvalidity, args, true).unwrap().definite
}

#[test]
fn open_creates_owned_dir_and_state_db() {
    let dir = tempdir().unwrap();
    let _b = backend(dir.path());
    assert!(dir.path().join("xapian-rs").is_dir());
    assert!(dir.path().join("xapian-rs").join("state.db").exists());
}

#[test]
fn lookup_on_unindexed_mailbox_is_empty() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    let out = b.lookup(G, 1, &[body("foo")], true).unwrap();
    assert!(out.definite.is_empty() && out.maybe.is_empty());
}

#[test]
fn index_then_lookup_and_uidvalidity_mismatch() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 7, 1, "Bitte die Rechnung pruefen");
    assert_eq!(lookup(&mut b, G, 7, &[body("rechnung")]), vec![1]);
    // Wrong uidvalidity: stale index must not answer.
    assert!(b.lookup(G, 8, &[body("rechnung")], true).unwrap().definite.is_empty());
    assert_eq!(b.last_uid(G, 7).unwrap(), 1);
    assert_eq!(b.last_uid(G, 8).unwrap(), 0);
}

#[test]
fn header_and_body_are_both_searchable() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        assert!(ctx.set_build_key(1, 0, Some("Subject"), None, None));
        ctx.build_more(b"Angebot");
        assert!(ctx.set_build_key(1, 2, None, Some("text/plain"), None));
        ctx.build_more(b"Hier ist das Angebot");
        assert!(ctx.deinit());
    }
    assert_eq!(lookup(&mut b, G, 1, &[body("angebot")]), vec![1]);
    let subject = SearchArg {
        kind: ArgKind::Header,
        header: Some("subject".into()),
        value: "angebot".into(),
        negated: false,
    };
    assert_eq!(lookup(&mut b, G, 1, &[subject]), vec![1]);
    assert!(lookup(&mut b, G, 1, &[body("keinwort")]).is_empty());
}

#[test]
fn corrupt_db_is_rebuilt_on_update_path() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    for entry in std::fs::read_dir(&db_path).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::write(&p, b"garbage").unwrap();
        }
    }
    // Lookup on a corrupt DB must return an error (never an empty result).
    let err = b.lookup(G, 1, &[body("rechnung")], true);
    assert!(err.is_err(), "corrupt lookup must error: {err:?}");
    // Update path resets the corrupt index and fails this batch so Dovecot
    // reindexes from the beginning instead of skipping missing older UIDs.
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        assert!(!ctx.set_build_key(2, 2, None, Some("text/plain"), None));
        assert!(!ctx.deinit());
    }
    assert_eq!(b.last_uid(G, 1).unwrap(), 0);
    // Retrying from the first mail rebuilds the mailbox.
    index_mail(&mut b, G, 1, 1, "rechnung");
    index_mail(&mut b, G, 1, 2, "angebot");
    assert_eq!(b.last_uid(G, 1).unwrap(), 2);
    assert_eq!(lookup(&mut b, G, 1, &[body("rechnung")]), vec![1]);
    assert_eq!(lookup(&mut b, G, 1, &[body("angebot")]), vec![2]);
}

#[test]
fn rescan_only_drops_visible_mailboxes() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    index_mail(&mut b, G2, 1, 1, "angebot");
    // Only G is visible in this namespace: G2 (e.g. a shared mailbox indexed
    // elsewhere) must keep its index and state.
    b.rescan(&[G.to_string()]).unwrap();
    assert_eq!(b.last_uid(G, 1).unwrap(), 0);
    assert!(!dir.path().join("xapian-rs").join(format!("db_{G}")).exists());
    assert_eq!(b.last_uid(G2, 1).unwrap(), 1);
    assert_eq!(lookup(&mut b, G2, 1, &[body("angebot")]), vec![1]);
    // When it becomes visible, rescan drops it too.
    b.rescan(&[G2.to_string()]).unwrap();
    assert_eq!(b.last_uid(G2, 1).unwrap(), 0);
}

#[test]
fn optimize_applies_expunges() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    index_mail(&mut b, G, 1, 2, "angebot");
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        ctx.expunge(2);
        assert!(ctx.deinit());
    }
    // Tombstone is queued, not yet applied.
    assert_eq!(lookup(&mut b, G, 1, &[body("angebot")]), vec![2]);
    b.optimize().unwrap();
    assert!(lookup(&mut b, G, 1, &[body("angebot")]).is_empty());
    assert_eq!(lookup(&mut b, G, 1, &[body("rechnung")]), vec![1]);
}

#[test]
fn invalid_guid_is_rejected() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    assert!(b.lookup("../evil", 1, &[body("x")], true).is_err());
    let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
    ctx.set_mailbox(Some("../evil"), 1, false);
    assert!(!ctx.set_build_key(1, 2, None, Some("text/plain"), None));
    assert!(!ctx.deinit());
}

#[test]
fn lookup_multi_attributes_hits_per_box() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    index_mail(&mut b, G2, 1, 1, "angebot");
    let boxes = vec![(G.to_string(), 1u32), (G2.to_string(), 1u32)];
    let out = b.lookup_multi(&boxes, &[body("angebot")], true).unwrap();
    assert_eq!(out.len(), 2);
    assert!(out[0].definite.is_empty());
    assert_eq!(out[1].definite, vec![1]);
    assert_eq!(out[1].claimed, vec![0]);

    // Inactive (unknown) box yields an empty outcome without error.
    let boxes2 = vec![(G.to_string(), 1u32), (G2.to_string(), 9u32)];
    let out2 = b.lookup_multi(&boxes2, &[body("rechnung")], true).unwrap();
    assert_eq!(out2[0].definite, vec![1]);
    assert!(out2[1].definite.is_empty());

    // Corrupt box is an error, not a silent empty result.
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G2}"));
    for entry in std::fs::read_dir(&db_path).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::write(&p, b"garbage").unwrap();
        }
    }
    assert!(b.lookup_multi(&boxes, &[body("angebot")], true).is_err());
}

#[test]
fn missing_db_with_live_state_is_an_error() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    std::fs::remove_dir_all(&db_path).unwrap();
    assert!(b.lookup(G, 1, &[body("rechnung")], true).is_err());
    let boxes = vec![(G.to_string(), 1u32), (G2.to_string(), 1u32)];
    assert!(b.lookup_multi(&boxes, &[body("rechnung")], true).is_err());
}

#[test]
fn text_search_uses_headers_names_mime_headers_and_body() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        assert!(ctx.set_build_key(1, 0, Some("Subject"), None, None));
        ctx.build_more(b"Angebot");
        assert!(ctx.set_build_key(1, 0, Some("X-Secret"), None, None));
        ctx.build_more(b"geheim");
        assert!(ctx.set_build_key(1, 1, Some("Content-Type"), None, None));
        ctx.build_more(b"text/plain");
        assert!(ctx.set_build_key(1, 2, None, Some("text/plain"), None));
        ctx.build_more(b"koerperwort");
        assert!(ctx.deinit());
    }
    let text = |v: &str| SearchArg {
        kind: ArgKind::Text,
        header: None,
        value: v.to_string(),
        negated: false,
    };
    for term in ["angebot", "secret", "geheim", "content", "koerperwort"] {
        let out = b.lookup(G, 1, &[text(term)], true).unwrap();
        assert_eq!(out.claimed, vec![0], "term {term}");
        assert_eq!(out.definite, vec![1], "term {term}");
    }
}

#[test]
fn reset_fails_when_stale_index_cannot_be_removed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    let original = std::fs::metadata(&db_path).unwrap().permissions();
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
    ctx.set_mailbox(Some(G), 2, false);
    let still_there = db_path.exists();
    let want = ctx.set_build_key(1, 2, None, Some("text/plain"), None);
    let ok = ctx.deinit();
    std::fs::set_permissions(&db_path, original).unwrap();
    if still_there {
        // non-root: removal failed, so the update must fail instead of leaving
        // stale documents behind a reset watermark
        assert!(!want);
        assert!(!ok);
    }
}

#[test]
fn optimize_keeps_tombstones_when_deletion_fails() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    index_mail(&mut b, G, 1, 2, "angebot");
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        ctx.expunge(2);
        assert!(ctx.deinit());
    }
    assert_eq!(b.state.peek_expunges(G, 10).unwrap(), vec![2]);
    // Break the index so optimize fails after peeking.
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    for entry in std::fs::read_dir(&db_path).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::write(&p, b"garbage").unwrap();
        }
    }
    assert!(b.optimize().is_err());
    // Tombstone must still be queued so a later optimize (after rebuild) can apply it.
    assert_eq!(b.state.peek_expunges(G, 10).unwrap(), vec![2]);
}

#[test]
fn lock_contention_fails_update_and_recovers() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    let held = xapian_index::XapianDb::open_or_create(&db_path).unwrap();
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        assert!(!ctx.set_build_key(2, 2, None, Some("text/plain"), None));
        assert!(!ctx.deinit());
    }
    drop(held);
    // State stayed intact and the next session works.
    index_mail(&mut b, G, 1, 2, "angebot");
    assert_eq!(lookup(&mut b, G, 1, &[body("angebot")]), vec![2]);
    assert_eq!(b.last_uid(G, 1).unwrap(), 2);
}

#[test]
fn missing_db_is_rebuilt_on_update_path() {
    let dir = tempdir().unwrap();
    let mut b = backend(dir.path());
    index_mail(&mut b, G, 1, 1, "rechnung");
    assert_eq!(b.last_uid(G, 1).unwrap(), 1);
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    std::fs::remove_dir_all(&db_path).unwrap();
    // The update path must notice that the state claims indexed UIDs whose
    // database is gone, reset the watermark and fail this batch instead of
    // silently starting an empty database behind a live watermark.
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        assert!(!ctx.set_build_key(2, 2, None, Some("text/plain"), None));
        assert!(!ctx.deinit());
    }
    assert_eq!(b.last_uid(G, 1).unwrap(), 0);
    // Re-indexing from UID 1 again restores the complete index.
    index_mail(&mut b, G, 1, 1, "rechnung");
    index_mail(&mut b, G, 1, 2, "angebot");
    assert_eq!(b.last_uid(G, 1).unwrap(), 2);
    assert_eq!(lookup(&mut b, G, 1, &[body("rechnung")]), vec![1]);
}

#[test]
fn session_budget_commits_early_in_update_path() {
    use fts_core::index::{Expr, Index};
    let dir = tempdir().unwrap();
    let cfg = SearchConfig { session_max_bytes: 12, ..SearchConfig::default() };
    let mut b = Backend::open(cfg, 0, dir.path()).unwrap();
    let db_path = dir.path().join("xapian-rs").join(format!("db_{G}"));
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        for (uid, text) in [(1u32, "rechnung"), (2, "angebot"), (3, "vertrag")] {
            assert!(ctx.set_build_key(uid, 2, None, Some("text/plain"), None));
            ctx.build_more(text.as_bytes());
        }
        // Docs 1+2 (8+7 bytes) exceeded the 12-byte budget during
        // set_build_key(3) and must already be committed and visible.
        let db = xapian_index::XapianDb::open(&db_path).unwrap();
        let q = Expr::Term { prefix: "B".into(), term: "Brechnung".into() };
        assert_eq!(db.search(&q, 10).unwrap(), vec![1]);
        let q2 = Expr::Term { prefix: "B".into(), term: "Bangebot".into() };
        assert_eq!(db.search(&q2, 10).unwrap(), vec![2]);
        assert!(ctx.deinit());
    }
    assert_eq!(b.last_uid(G, 1).unwrap(), 3);
    assert_eq!(lookup(&mut b, G, 1, &[body("vertrag")]), vec![3]);
    assert_eq!(lookup(&mut b, G, 1, &[body("rechnung")]), vec![1]);
}

#[test]
fn batch_indexing_with_index_threads_indexes_all_mails() {
    let dir = tempdir().unwrap();
    let cfg = SearchConfig { index_threads: 4, ..SearchConfig::default() };
    let mut b = Backend::open(cfg, 0, dir.path()).unwrap();
    {
        let mut ctx = UpdateCtx::new(&mut b as *mut Backend);
        ctx.set_mailbox(Some(G), 1, false);
        for uid in 1..=20u32 {
            assert!(ctx.set_build_key(uid, 2, None, Some("text/plain"), None));
            ctx.build_more(format!("spezialwort{uid:02} gemeinsam").as_bytes());
        }
        assert!(ctx.deinit());
    }
    for uid in 1..=20u32 {
        assert_eq!(
            lookup(&mut b, G, 1, &[body(&format!("spezialwort{uid:02}"))]),
            vec![uid],
            "uid {uid}"
        );
    }
    assert_eq!(lookup(&mut b, G, 1, &[body("gemeinsam")]), (1..=20u32).collect::<Vec<_>>());
}

#[test]
fn rs_config_carries_index_threads() {
    use std::ffi::CString;
    let dir = tempdir().unwrap();
    let root = CString::new(dir.path().to_str().unwrap()).unwrap();
    let cfg = fts_xapian_rs::RsConfig {
        partial: 3,
        substring_max_terms: 250_000,
        substring_budget_ms: 200,
        substring_max_matches: 10_000,
        max_hits: 100_000,
        index_unknown_headers: false,
        verbose: 0,
        index_threads: 4,
    };
    let mut err: *mut std::ffi::c_char = std::ptr::null_mut();
    let rs = unsafe { fts_xapian_rs::rs_backend_new(&cfg, root.as_ptr(), &mut err) };
    assert!(!rs.is_null(), "backend_new failed");
    unsafe { fts_xapian_rs::rs_backend_free(rs) };
}
