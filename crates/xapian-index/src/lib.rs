//! Xapian bindings and index wrapper for fts-xapian-rs.

pub mod db;
pub use db::{search_multi, XapianDb};
pub use xapian_rusty as raw;
