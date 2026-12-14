# Vendored copy of xapian-rusty 0.1.3

Upstream: https://crates.io/crates/xapian-rusty (MIT, Valeriy Bushenev).
Local changes:

- `build.rs`: find Xapian via `XAPIAN_PREFIX`, pkg-config or common prefixes;
  locate the cxx-generated bridge header; link `xapian` (upstream linked `xapianm`).
- Port to Xapian 2.x: removed `Chert`/`InMemory` special cases, replaced
  `MSet::get_doc_by_index` with `mset[i].get_document()`.
- Added bridge functions: `new_query_term`, `new_query_match_all`,
  `new_query_match_nothing`, `allterms_prefix` + `TermList` accessors,
  `term_exists`, `Document::get_data`.
- Rust API: `Query::new_term(term)` (full indexed term, prefix included),
  `Query::match_all/match_nothing/new_and/new_or`,
  `Database::allterms_begin(prefix)`, `Database::term_exists(term)`,
  `Document::get_data()`.
