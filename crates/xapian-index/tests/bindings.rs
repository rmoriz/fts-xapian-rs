use tempfile::tempdir;
use xapian_index::raw::{
    Database, Document, Query, TermGenerator, WritableDatabase, DB_CREATE_OR_OPEN,
};

fn make_db(path: &str) {
    let mut w = WritableDatabase::new(path, DB_CREATE_OR_OPEN, 0).unwrap();
    let mut doc = Document::new().unwrap();
    doc.set_data("7").unwrap();
    let mut tg = TermGenerator::new().unwrap();
    tg.set_document(&mut doc).unwrap();
    tg.index_text_with_prefix("foo bar", "B").unwrap();
    w.replace_document("Q7", &mut doc).unwrap();
    w.commit().unwrap();
}

fn search_data(db: &mut Database, q: &mut Query) -> Vec<String> {
    let mut enq = db.new_enquire().unwrap();
    enq.set_query(q).unwrap();
    let mut mset = enq.get_mset(0, 100).unwrap();
    let mut it = mset.iterator().unwrap();
    let mut out = Vec::new();
    while it.is_next().unwrap() {
        out.push(it.get_document_data().unwrap());
        it.next().unwrap();
    }
    out
}

#[test]
fn terms_term_exists_and_data() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    make_db(path.to_str().unwrap());
    let mut db = Database::new_with_path(path.to_str().unwrap(), 0).unwrap();
    let terms = db.allterms_begin("B").unwrap();
    assert!(terms.contains(&"Bfoo".to_string()));
    assert!(terms.contains(&"Bbar".to_string()));
    assert!(terms.iter().all(|t| t.starts_with('B')));
    assert!(db.term_exists("Bfoo").unwrap());
    assert!(!db.term_exists("Bzzz").unwrap());
}

#[test]
fn leaf_matchall_matchnothing_and_combination() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    make_db(path.to_str().unwrap());
    let mut db = Database::new_with_path(path.to_str().unwrap(), 0).unwrap();

    let mut q = Query::new_term("Bfoo").unwrap();
    assert_eq!(search_data(&mut db, &mut q), vec!["7".to_string()]);

    let mut q = Query::match_all().unwrap();
    assert_eq!(search_data(&mut db, &mut q), vec!["7".to_string()]);

    let mut q = Query::match_nothing().unwrap();
    assert!(search_data(&mut db, &mut q).is_empty());

    let mut q = Query::new_and(
        Query::new_term("Bfoo").unwrap(),
        Query::new_term("Bbar").unwrap(),
    )
    .unwrap();
    assert_eq!(search_data(&mut db, &mut q), vec!["7".to_string()]);

    let mut q = Query::new_or(
        Query::new_term("Bzzz").unwrap(),
        Query::new_term("Bbar").unwrap(),
    )
    .unwrap();
    assert_eq!(search_data(&mut db, &mut q), vec!["7".to_string()]);
}

#[test]
fn document_get_data() {
    let mut doc = Document::new().unwrap();
    doc.set_data("42").unwrap();
    assert_eq!(doc.get_data().unwrap(), "42");
}
