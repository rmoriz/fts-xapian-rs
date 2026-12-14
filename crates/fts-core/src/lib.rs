//! Core logic of the fts-xapian-rs Dovecot FTS backend.

pub mod doc;
pub mod field;
pub mod index;
pub mod lookup;
pub mod normalize;
pub mod search;
pub mod session;
pub mod state;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
