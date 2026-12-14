use fts_core::index::{Expr, Index, IndexError};
use fts_core::lookup::{run_lookup, LookupOutcome};
use fts_core::search::{ArgKind, SearchArg, SearchConfig};

struct FakeIndex {
    terms: Vec<String>,
    result: Result<Vec<u32>, IndexError>,
}

impl Index for FakeIndex {
    fn terms(&self, _prefix: &str) -> Result<Vec<String>, IndexError> {
        Ok(self.terms.clone())
    }
    fn search(&self, _expr: &Expr, _max_hits: u32) -> Result<Vec<u32>, IndexError> {
        self.result.clone()
    }
}

fn body(v: &str) -> SearchArg {
    SearchArg { kind: ArgKind::Body, header: None, value: v.to_string(), negated: false }
}

fn idx(result: Result<Vec<u32>, IndexError>) -> FakeIndex {
    FakeIndex { terms: vec!["Bfoo".into(), "Bfoobar".into()], result }
}

#[test]
fn definite_goes_to_definite_sorted_and_deduped() {
    let out = run_lookup(&[body("foo")], true, &idx(Ok(vec![9, 2, 9, 5])), &SearchConfig::default()).unwrap();
    assert_eq!(out, LookupOutcome { claimed: vec![0], definite: vec![2, 5, 9], maybe: vec![] });
}

#[test]
fn maybe_goes_to_maybe_sorted_and_deduped() {
    let out = run_lookup(&[body("foo bar")], true, &idx(Ok(vec![9, 2, 9])), &SearchConfig::default()).unwrap();
    assert_eq!(out, LookupOutcome { claimed: vec![0], definite: vec![], maybe: vec![2, 9] });
}

#[test]
fn fallback_yields_empty_outcome() {
    let out = run_lookup(&[], true, &idx(Err(IndexError::Io("x".into()))), &SearchConfig::default()).unwrap();
    assert_eq!(out, LookupOutcome::default());
}

#[test]
fn too_many_hits_yields_empty_outcome() {
    let out = run_lookup(&[body("foo")], true, &idx(Err(IndexError::TooManyHits)), &SearchConfig::default()).unwrap();
    assert_eq!(out, LookupOutcome { claimed: vec![], definite: vec![], maybe: vec![] });
}

#[test]
fn other_errors_propagate() {
    let e = run_lookup(&[body("foo")], true, &idx(Err(IndexError::Corrupt("bad".into()))), &SearchConfig::default());
    assert!(matches!(e, Err(IndexError::Corrupt(_))));
}

#[test]
fn too_many_hits_reports_note() {
    use fts_core::lookup::{run_lookup_with, LookupNote};
    let (out, note) = run_lookup_with(&[body("foo")], true, &idx(Err(IndexError::TooManyHits)), &SearchConfig::default()).unwrap();
    assert_eq!(note, LookupNote::TooManyHits);
    assert_eq!(out, LookupOutcome::default());
    let (_, note) = run_lookup_with(&[body("foo")], true, &idx(Ok(vec![1])), &SearchConfig::default()).unwrap();
    assert_eq!(note, LookupNote::None);
}
