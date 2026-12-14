use std::collections::HashMap;

use fts_core::index::{expr_and, expr_or, Expr, Index, IndexError};
use fts_core::search::{plan_level, ArgKind, Plan, SearchArg, SearchConfig};

struct FakeIndex {
    terms: HashMap<String, Vec<String>>,
    fail: bool,
}

impl FakeIndex {
    fn new(pairs: &[(&str, &[&str])]) -> Self {
        let mut terms = HashMap::new();
        for (prefix, list) in pairs {
            terms.insert(
                (*prefix).to_string(),
                list.iter().map(|s| (*s).to_string()).collect(),
            );
        }
        Self { terms, fail: false }
    }
}

impl Index for FakeIndex {
    fn terms(&self, prefix: &str) -> Result<Vec<String>, IndexError> {
        if self.fail {
            return Err(IndexError::Io("boom".into()));
        }
        Ok(self.terms.get(prefix).cloned().unwrap_or_default())
    }
    fn search(&self, _expr: &Expr, _max_hits: u32) -> Result<Vec<u32>, IndexError> {
        Ok(vec![])
    }
}

fn body(v: &str) -> SearchArg {
    SearchArg { kind: ArgKind::Body, header: None, value: v.to_string(), negated: false }
}
fn text(v: &str) -> SearchArg {
    SearchArg { kind: ArgKind::Text, header: None, value: v.to_string(), negated: false }
}
fn header(name: &str, v: &str) -> SearchArg {
    SearchArg { kind: ArgKind::Header, header: Some(name.to_string()), value: v.to_string(), negated: false }
}
fn other() -> SearchArg {
    SearchArg { kind: ArgKind::Other, header: None, value: "\\Flagged".into(), negated: false }
}
fn term(p: &str, t: &str) -> Expr {
    Expr::Term { prefix: p.to_string(), term: t.to_string() }
}
fn cfg() -> SearchConfig {
    SearchConfig::default()
}
fn base_index() -> FakeIndex {
    FakeIndex::new(&[
        ("B", &["Brechnung", "Brechnungen", "Bfoo", "Bbar", "Bbaz"]),
        ("S", &["Ssubjekt"]),
    ])
}

#[test]
fn single_token_body_is_definite_and_exact() {
    let p = plan_level(&[body("rechnung")], true, &base_index(), &cfg());
    assert_eq!(
        p,
        Plan::Definite {
            expr: expr_or(vec![term("B", "Brechnung"), term("B", "Brechnungen")]),
            claimed: vec![0],
        }
    );
}

#[test]
fn multi_token_body_is_maybe() {
    let p = plan_level(&[body("foo bar")], true, &base_index(), &cfg());
    assert_eq!(
        p,
        Plan::Maybe {
            expr: expr_and(vec![expr_or(vec![term("B", "Bfoo")]), expr_or(vec![term("B", "Bbar")])]),
            claimed: vec![0],
        }
    );
}

#[test]
fn punctuation_falls_back() {
    assert_eq!(plan_level(&[body("foo-bar")], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn empty_value_falls_back() {
    assert_eq!(plan_level(&[body("")], true, &base_index(), &cfg()), Plan::Fallback);
    assert_eq!(plan_level(&[body("   ")], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn negated_arg_falls_back() {
    let mut a = body("foo");
    a.negated = true;
    assert_eq!(plan_level(&[a], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn token_longer_than_64_bytes_falls_back() {
    let long = "a".repeat(65);
    assert_eq!(plan_level(&[body(&long)], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn term_budget_exceeded_falls_back() {
    let mut c = cfg();
    c.substring_max_terms = 2;
    assert_eq!(plan_level(&[body("foo")], true, &base_index(), &c), Plan::Fallback);
}

#[test]
fn no_matching_term_is_definite_nothing() {
    let p = plan_level(&[body("zzz")], true, &base_index(), &cfg());
    assert_eq!(p, Plan::Definite { expr: Expr::Nothing, claimed: vec![0] });
}

#[test]
fn and_level_drops_unhandled_args() {
    let p = plan_level(&[body("foo"), other()], true, &base_index(), &cfg());
    assert_eq!(p, Plan::Definite { expr: expr_or(vec![term("B", "Bfoo")]), claimed: vec![0] });
}

#[test]
fn claimed_keeps_original_indices() {
    let p = plan_level(&[other(), body("foo"), other(), body("bar")], true, &base_index(), &cfg());
    assert_eq!(
        p,
        Plan::Definite {
            expr: expr_and(vec![expr_or(vec![term("B", "Bfoo")]), expr_or(vec![term("B", "Bbar")])]),
            claimed: vec![1, 3],
        }
    );
}

#[test]
fn or_level_with_multitoken_is_maybe() {
    let p = plan_level(&[body("foo"), body("bar baz")], false, &base_index(), &cfg());
    assert_eq!(
        p,
        Plan::Maybe {
            expr: expr_or(vec![
                expr_or(vec![term("B", "Bfoo")]),
                expr_and(vec![expr_or(vec![term("B", "Bbar")]), expr_or(vec![term("B", "Bbaz")])]),
            ]),
            claimed: vec![0, 1],
        }
    );
}

#[test]
fn header_argument_uses_header_prefix() {
    let p = plan_level(&[header("Subject", "sub")], true, &base_index(), &cfg());
    assert_eq!(p, Plan::Definite { expr: expr_or(vec![term("S", "Ssubjekt")]), claimed: vec![0] });
}

#[test]
fn unknown_header_only_handled_when_index_unknown_headers_enabled() {
    // default: unknown headers are not indexed -> must fall back to the scan
    assert_eq!(plan_level(&[header("X-Other", "foo")], true, &base_index(), &cfg()), Plan::Fallback);
    let c = SearchConfig { index_unknown_headers: true, ..SearchConfig::default() };
    let p = plan_level(&[header("X-Other", "foo")], true, &base_index(), &c);
    assert!(matches!(p, Plan::Definite { .. }));
}

#[test]
fn prefix_letters_are_not_matched_as_substring() {
    let idx = FakeIndex::new(&[("h7dc041f0", &["h7dc041f0abc"])]);
    let c = SearchConfig { index_unknown_headers: true, ..SearchConfig::default() };
    let p = plan_level(&[header("X-Spam-Flag", "h7dc041f0")], true, &idx, &c);
    assert_eq!(p, Plan::Definite { expr: Expr::Nothing, claimed: vec![0] });
}

#[test]
fn text_uses_combined_header_and_body_fields() {
    let idx = FakeIndex::new(&[
        ("X", &["Xrechnung", "Xsubjekt"]),
        ("B", &["Brechnung"]),
    ]);
    let p = plan_level(&[text("rechnung")], true, &idx, &cfg());
    assert_eq!(
        p,
        Plan::Definite {
            expr: expr_or(vec![term("X", "Xrechnung"), term("B", "Brechnung")]),
            claimed: vec![0],
        }
    );
}

#[test]
fn whitespace_padded_token_falls_back() {
    assert_eq!(plan_level(&[body(" foo ")], true, &base_index(), &cfg()), Plan::Fallback);
    assert_eq!(plan_level(&[body("foo ")], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn email_like_token_falls_back() {
    assert_eq!(plan_level(&[body("a@b.c")], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn index_terms_error_falls_back() {
    let mut idx = base_index();
    idx.fail = true;
    assert_eq!(plan_level(&[body("foo")], true, &idx, &cfg()), Plan::Fallback);
}

#[test]
fn wildcard_tokens_fall_back_to_dovecot_scan() {
    assert_eq!(plan_level(&[body("*foo*")], true, &base_index(), &cfg()), Plan::Fallback);
    assert_eq!(plan_level(&[body("foo*")], true, &base_index(), &cfg()), Plan::Fallback);
}

#[test]
fn defaults_cover_large_mailbox_term_lists() {
    let c = SearchConfig::default();
    assert_eq!(c.substring_max_terms, 10_000_000);
    assert_eq!(c.substring_budget_ms, 5_000);
    assert_eq!(c.substring_max_matches, 10_000);
}

#[test]
fn matching_term_budget_exceeded_falls_back() {
    let idx = FakeIndex::new(&[("B", &["Brechnung", "Brechnungen"])]);
    let mut c = cfg();
    c.substring_max_matches = 1;
    assert_eq!(plan_level(&[body("rechnung")], true, &idx, &c), Plan::Fallback);
}
