use fts_core::index::{expr_and, expr_or, Expr, Index, IndexError};
use tempfile::tempdir;
use xapian_index::XapianDb;

fn term(p: &str, t: &str) -> Expr {
    Expr::Term { prefix: p.to_string(), term: t.to_string() }
}

fn parts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(p, t)| ((*p).to_string(), (*t).to_string())).collect()
}

fn indexed_db(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("db_0123456789abcdef0123456789abcdef");
    let mut db = XapianDb::open_or_create(&path).unwrap();
    db.replace_document(7, &parts(&[("B", "foo bar"), ("S", "rechnung")])).unwrap();
    db.replace_document(9, &parts(&[("B", "baz"), ("S", "angebot")])).unwrap();
    db.commit().unwrap();
    path
}

#[test]
fn indexed_documents_are_searchable_after_commit() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();
    assert_eq!(db.search(&term("B", "Bfoo"), 100).unwrap(), vec![7]);
    assert_eq!(db.search(&term("S", "Srechnung"), 100).unwrap(), vec![7]);
    assert_eq!(db.search(&term("B", "Bbaz"), 100).unwrap(), vec![9]);
}

#[test]
fn delete_and_replace() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let mut db = XapianDb::open_or_create(&path).unwrap();
    db.replace_document(7, &parts(&[("B", "neu")])).unwrap();
    db.commit().unwrap();
    assert_eq!(db.search(&term("B", "Bfoo"), 100).unwrap(), Vec::<u32>::new());
    assert_eq!(db.search(&term("B", "Bneu"), 100).unwrap(), vec![7]);
    db.delete_document(9).unwrap();
    db.commit().unwrap();
    assert_eq!(db.search(&term("B", "Bbaz"), 100).unwrap(), Vec::<u32>::new());
}

#[test]
fn open_does_not_create_and_maps_errors() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("does-not-exist");
    let err = XapianDb::open(&path).err().unwrap();
    assert!(matches!(err, IndexError::Corrupt(_) | IndexError::Io(_)), "{err:?}");
    assert!(!path.exists());
}

#[test]
fn truncated_db_is_corrupt_not_empty() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    for entry in std::fs::read_dir(&path).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::write(&p, b"not a xapian database").unwrap();
        }
    }
    let err = XapianDb::open(&path).err().expect("open must fail");
    assert!(matches!(err, IndexError::Corrupt(_)), "{err:?}");
    let err2 = XapianDb::open_or_create(&path).err().expect("open_or_create must fail");
    assert!(matches!(err2, IndexError::Corrupt(_)), "{err2:?}");
}

#[test]
fn max_hits_overflow_is_too_many_hits() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();
    let q = expr_or(vec![term("B", "Bfoo"), term("B", "Bbaz")]);
    assert_eq!(db.search(&q, 2).unwrap(), vec![7, 9]);
    assert!(matches!(db.search(&q, 1), Err(IndexError::TooManyHits)));
}

#[test]
fn and_or_and_nothing_expressions() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();
    let and = expr_and(vec![term("B", "Bfoo"), term("S", "Srechnung")]);
    assert_eq!(db.search(&and, 10).unwrap(), vec![7]);
    let none = expr_and(vec![term("B", "Bfoo"), term("S", "Sangebot")]);
    assert_eq!(db.search(&none, 10).unwrap(), Vec::<u32>::new());
    assert_eq!(db.search(&Expr::Nothing, 10).unwrap(), Vec::<u32>::new());
}

#[test]
fn terms_are_sorted_under_prefix() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();
    let mut terms = db.terms("B").unwrap();
    assert!(terms.contains(&"Bfoo".to_string()));
    assert!(terms.contains(&"Bbar".to_string()));
    assert!(terms.contains(&"Bbaz".to_string()));
    let sorted = {
        let mut t = terms.clone();
        t.sort();
        t
    };
    assert_eq!(terms, sorted);
    terms.dedup();
    assert!(db.terms("Q").unwrap().iter().all(|t| t.starts_with('Q')));
}

#[test]
fn term_exists_on_read_and_write_handle() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();
    assert!(db.term_exists("Q7").unwrap());
    assert!(!db.term_exists("Q8").unwrap());
    let mut w = XapianDb::open_or_create(&path).unwrap();
    w.replace_document(8, &parts(&[("B", "acht")])).unwrap();
    w.commit().unwrap();
    assert!(w.term_exists("Q8").unwrap());
}

#[test]
fn readonly_handle_rejects_writes() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let mut db = XapianDb::open(&path).unwrap();
    assert!(matches!(db.replace_document(1, &parts(&[("B", "x")])), Err(IndexError::Io(_))));
    assert!(matches!(db.commit(), Err(IndexError::Io(_))));
    assert!(matches!(db.delete_document(7), Err(IndexError::Io(_))));
}

#[test]
fn second_writer_fails_with_lock_after_bounded_retry() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db_lock");
    let _first = XapianDb::open_or_create(&path).unwrap();
    let start = std::time::Instant::now();
    let err = XapianDb::open_or_create(&path).err().expect("second writer must fail");
    let elapsed = start.elapsed();
    assert!(matches!(err, IndexError::Lock(_)), "{err:?}");
    assert!(elapsed >= std::time::Duration::from_millis(900), "retried too briefly: {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(6), "waited too long: {elapsed:?}");
}

#[test]
fn search_multi_attributes_hits_per_box() {
    let dir = tempdir().unwrap();
    let pa = dir.path().join("db_a");
    let pb = dir.path().join("db_b");
    {
        let mut a = XapianDb::open_or_create(&pa).unwrap();
        a.replace_document(7, &parts(&[("B", "foo")])).unwrap();
        a.commit().unwrap();
        let mut b = XapianDb::open_or_create(&pb).unwrap();
        b.replace_document(3, &parts(&[("B", "foo bar")])).unwrap();
        b.replace_document(5, &parts(&[("B", "bar")])).unwrap();
        b.commit().unwrap();
    }
    let q = expr_or(vec![term("B", "Bfoo"), term("B", "Bbar")]);
    let res = xapian_index::search_multi(&[pa.as_path(), pb.as_path()], &q, 10).unwrap();
    assert_eq!(res, vec![vec![7], vec![3, 5]]);
    // Second box only for a term that only exists there.
    let q2 = term("B", "Bbar");
    let res2 = xapian_index::search_multi(&[pa.as_path(), pb.as_path()], &q2, 10).unwrap();
    assert_eq!(res2, vec![Vec::<u32>::new(), vec![3, 5]]);
    // Only second box queried alone still maps correctly.
    let res3 = xapian_index::search_multi(&[pb.as_path()], &q2, 10).unwrap();
    assert_eq!(res3, vec![vec![3, 5]]);
    // Total hits over all boxes exceeding max_hits -> TooManyHits.
    assert!(matches!(
        xapian_index::search_multi(&[pa.as_path(), pb.as_path()], &q, 2),
        Err(IndexError::TooManyHits)
    ));
}

#[test]
fn long_words_are_indexed_beyond_64_bytes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db_long");
    let long = format!("{}rechnung{}", "x".repeat(60), "y".repeat(60));
    let mut db = XapianDb::open_or_create(&path).unwrap();
    db.replace_document(1, &parts(&[("B", &long)])).unwrap();
    db.commit().unwrap();
    let db = XapianDb::open(&path).unwrap();
    let terms = db.terms("B").unwrap();
    assert!(
        terms.iter().any(|t| t.contains("rechnung")),
        "long word not indexed: {terms:?}"
    );
    let hit = terms.iter().find(|t| t.contains("rechnung")).unwrap();
    let q = Expr::Term { prefix: "B".into(), term: hit.clone() };
    assert_eq!(db.search(&q, 10).unwrap(), vec![1]);
}

#[test]
fn in_process_writer_serializes_after_first_is_dropped() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db_serial");
    let mut first = XapianDb::open_or_create(&path).unwrap();
    first.replace_document(1, &parts(&[("B", "eins")])).unwrap();
    first.commit().unwrap();
    let p2 = path.clone();
    let handle = std::thread::spawn(move || -> Result<(), String> {
        let mut second = XapianDb::open_or_create(&p2).map_err(|e| e.to_string())?;
        second.replace_document(2, &parts(&[("B", "zwei")])).map_err(|e| e.to_string())?;
        second.commit().map_err(|e| e.to_string())
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    drop(first);
    handle
        .join()
        .unwrap()
        .expect("second writer should get the lock after first is dropped");
    let db = XapianDb::open(&path).unwrap();
    let q = expr_or(vec![term("B", "Beins"), term("B", "Bzwei")]);
    assert_eq!(db.search(&q, 10).unwrap(), vec![1, 2]);
}

#[test]
fn zero_byte_and_truncated_db_are_never_read_as_empty() {
    let dir = tempdir().unwrap();
    // directory with only an empty iamglass file
    let zero = dir.path().join("db_zero");
    std::fs::create_dir_all(&zero).unwrap();
    std::fs::write(zero.join("iamglass"), b"").unwrap();
    assert!(matches!(XapianDb::open(&zero), Err(IndexError::Corrupt(_) | IndexError::Io(_))));

    // truncate the largest file of a valid database to half its size
    let path = dir.path().join("db_trunc");
    {
        let mut db = XapianDb::open_or_create(&path).unwrap();
        db.replace_document(1, &parts(&[("B", "foo bar baz")])).unwrap();
        db.commit().unwrap();
    }
    let mut largest: Option<(std::path::PathBuf, u64)> = None;
    for entry in std::fs::read_dir(&path).unwrap() {
        let p = entry.unwrap().path();
        let len = std::fs::metadata(&p).unwrap().len();
        if p.is_file() && largest.as_ref().is_none_or(|(_, l)| len > *l) {
            largest = Some((p, len));
        }
    }
    let (victim, len) = largest.unwrap();
    assert!(len > 2, "no sizable file to truncate: {victim:?}");
    let f = std::fs::OpenOptions::new().write(true).open(&victim).unwrap();
    f.set_len(len / 4).unwrap();
    drop(f);

    let res = match XapianDb::open(&path) {
        Err(e) => Err(e),
        Ok(db) => db.search(&term("B", "Bfoo"), 10),
    };
    match res {
        Err(IndexError::Corrupt(_)) => {}
        other => panic!("truncated db must report Corrupt, got {other:?}"),
    }
}

#[test]
fn terms_containing_filters_and_respects_budget() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();

    let (hits, scanned, exceeded) = db.terms_containing("B", "foo", 100, 10_000).unwrap();
    assert_eq!(hits, vec!["Bfoo".to_string()]);
    assert_eq!(scanned, 3);
    assert!(!exceeded);

    // Budget of 1: examines one term, notices there are more, reports exceeded.
    let (_hits, scanned, exceeded) = db.terms_containing("B", "ba", 1, 10_000).unwrap();
    assert_eq!(scanned, 1);
    assert!(exceeded);

    // max_terms = 0 examines nothing but detects that the prefix has terms.
    let (hits, scanned, exceeded) = db.terms_containing("B", "foo", 0, 10_000).unwrap();
    assert!(hits.is_empty());
    assert_eq!(scanned, 0);
    assert!(exceeded);

    // Empty prefix is not "exceeded".
    let (hits, scanned, exceeded) = db.terms_containing("Z", "x", 10, 10_000).unwrap();
    assert!(hits.is_empty());
    assert_eq!(scanned, 0);
    assert!(!exceeded);
}

#[test]
fn parallel_batch_builds_searchable_documents() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db_parallel");
    let docs: Vec<(u32, Vec<(String, String)>)> = (1..=20u32)
        .map(|uid| {
            let text = format!("eigenes wort{uid} gemeinsam");
            (uid, parts(&[("B", &text), ("S", &format!("betreff{uid}"))]))
        })
        .collect();
    let mut db = XapianDb::open_or_create(&path).unwrap();
    let indexed = db.replace_documents(&docs, 4).unwrap();
    assert_eq!(indexed, (1..=20u32).collect::<Vec<_>>());
    db.commit().unwrap();
    let db = XapianDb::open(&path).unwrap();
    for uid in 1..=20u32 {
        let own = term("B", &format!("Bwort{uid}"));
        assert_eq!(db.search(&own, 100).unwrap(), vec![uid], "uid {uid}");
        let subject = term("S", &format!("Sbetreff{uid}"));
        assert_eq!(db.search(&subject, 100).unwrap(), vec![uid], "subject uid {uid}");
    }
    let common = db.search(&term("B", "Bgemeinsam"), 100).unwrap();
    assert_eq!(common, (1..=20u32).collect::<Vec<_>>());
}

#[test]
fn parallel_batch_build_error_does_not_deadlock() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db_parallel_err");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut db = XapianDb::open_or_create(&path).unwrap();
        let mut docs: Vec<(u32, Vec<(String, String)>)> = (1..=20u32)
            .map(|uid| (uid, parts(&[("B", "wort")])))
            .collect();
        docs[5].1 = vec![("LONGPREFIX".to_string(), "a".repeat(240))];
        let res = db.replace_documents(&docs, 2);
        let _ = done_tx.send(res.is_err());
    });
    let result = done_rx.recv_timeout(std::time::Duration::from_secs(5));
    assert_eq!(result, Ok(true), "build error must be returned without hanging");
    handle.join().unwrap();
}

#[test]
fn parallel_batch_last_duplicate_uid_wins() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db_parallel_dup");
    let huge: String = (0..20_000).map(|i| format!("wort{i} ")).collect();
    let mut docs: Vec<(u32, Vec<(String, String)>)> = (1..=20u32)
        .map(|uid| (uid, parts(&[("B", &format!("doc{uid:02}"))])))
        .collect();
    docs[0] = (1, parts(&[("B", &format!("fruehwort {huge}"))]));
    docs.push((1, parts(&[("B", "lastwort")])));
    let mut db = XapianDb::open_or_create(&path).unwrap();
    let uids = db.replace_documents(&docs, 4).unwrap();
    assert_eq!(
        uids,
        (1..=20u32).chain(std::iter::once(1)).collect::<Vec<_>>()
    );
    db.commit().unwrap();
    let db = XapianDb::open(&path).unwrap();
    assert_eq!(db.search(&term("B", "Blastwort"), 100).unwrap(), vec![1]);
    assert!(db.search(&term("B", "Bfruehwort"), 100).unwrap().is_empty());
}

#[test]
fn terms_containing_respects_match_budget() {
    let dir = tempdir().unwrap();
    let path = indexed_db(&dir);
    let db = XapianDb::open(&path).unwrap();
    let (hits, scanned, exceeded) = db.terms_containing("B", "ba", 100, 1).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(scanned, 2);
    assert!(exceeded, "more matching terms than max_matches must report exceeded");
}
