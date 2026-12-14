//! Xapian-backed mailbox index implementing `fts_core::index::Index`.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::{ArcMutexGuard, Mutex};

use fts_core::index::{Expr, Index, IndexError};
use crate::raw::{
    Database, Document, Query, TermGenerator, WritableDatabase, XError, DB_CREATE_OR_OPEN,
};

static IN_PROCESS_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn process_lock(path: &Path) -> Arc<Mutex<()>> {
    let reg = IN_PROCESS_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = reg.lock();
    Arc::clone(
        map.entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

pub struct XapianDb {
    path: PathBuf,
    writer: Option<WritableDatabase>,
    /// Lazily opened read handle, reused across all lookups on this handle
    /// (terms, search, term_exists) and dropped on commit so it never serves
    /// stale data. Saves three Xapian DB opens per lookup.
    reader: RefCell<Option<Database>>,
    /// Serialises writers for the same mailbox inside this process; held for
    /// as long as the writer handle lives. Declared last so it is released
    /// after `writer` is dropped.
    _guard: Option<ArcMutexGuard<parking_lot::RawMutex, ()>>,
}

fn map_err(e: XError) -> IndexError {
    match e {
        XError::Xapian(code) => match code {
            -2 => IndexError::Lock(format!("xapian lock error ({code})")),
            // DatabaseError (-9, generic, e.g. truncated files on Xapian 1.4),
            // DatabaseCorruptError, DatabaseCreateError, DatabaseOpeningError,
            // DatabaseVersionError all mean the database is unusable as-is and
            // the update path should rebuild it.
            -13..=-9 => IndexError::Corrupt(format!("xapian error {code}")),
            other => IndexError::Io(format!("xapian error {other}")),
        },
        XError::Io(e) => IndexError::Io(e.to_string()),
    }
}

fn path_str(path: &Path) -> Result<&str, IndexError> {
    path.to_str()
        .ok_or_else(|| IndexError::Io("non-utf8 index path".into()))
}

fn build_query(expr: &Expr) -> Result<Query, IndexError> {
    match expr {
        Expr::Nothing => Query::match_nothing().map_err(map_err),
        Expr::Term { term, .. } => Query::new_term(term).map_err(map_err),
        Expr::And(children) => {
            if children.is_empty() {
                return Query::match_all().map_err(map_err);
            }
            let mut it = children.iter();
            let mut q = build_query(it.next().unwrap())?;
            for c in it {
                let r = build_query(c)?;
                q = Query::new_and(q, r).map_err(map_err)?;
            }
            Ok(q)
        }
        Expr::Or(children) => {
            if children.is_empty() {
                return Query::match_nothing().map_err(map_err);
            }
            let mut it = children.iter();
            let mut q = build_query(it.next().unwrap())?;
            for c in it {
                let r = build_query(c)?;
                q = Query::new_or(q, r).map_err(map_err)?;
            }
            Ok(q)
        }
    }
}

/// Xapian document moved from a worker thread to the writer thread. Each
/// document is owned exclusively and only touched by one thread at a time.
struct SendDocument(Document);
unsafe impl Send for SendDocument {}

/// Build an immutable Xapian document from a UID and its folded parts.
pub fn build_document(uid: u32, parts: &[(String, String)]) -> Result<Document, IndexError> {
    let mut doc = Document::new().map_err(map_err)?;
    doc.set_data(&uid.to_string()).map_err(map_err)?;
    let mut tg = TermGenerator::new().map_err(map_err)?;
    // Xapian's default word limit is 64 bytes; long URLs/tokens in mail
    // text would otherwise be dropped and substring tokens inside them
    // would be missed. 240 keeps room for the one-byte prefix below the
    // 245-byte term limit.
    tg.set_max_word_length(240).map_err(map_err)?;
    tg.set_document(&mut doc).map_err(map_err)?;
    for (prefix, text) in parts {
        if !text.is_empty() {
            // The query planner only builds term/AND/OR expressions and
            // never uses phrase/NEAR operators, so positions would be
            // dead weight: they roughly double the index size.
            tg.index_text_without_positions_with_prefix(text, prefix)
                .map_err(map_err)?;
        }
    }
    // Store the document with docid == UID. Search results are then just
    // the MSet docids (no document fetch per hit). The unique term Q<uid>
    // is still added for delete_document(term) and debugging.
    doc.add_boolean_term(&format!("Q{uid}")).map_err(map_err)?;
    Ok(doc)
}

impl XapianDb {
    /// Open an existing database read-only. Never creates a database.
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        let db = Database::new_with_path(path_str(path)?, 0).map_err(map_err)?;
        Ok(Self {
            path: path.to_path_buf(),
            writer: None,
            reader: RefCell::new(Some(db)),
            _guard: None,
        })
    }

    /// Open or create a writable database.
    ///
    /// Writers for the same mailbox are serialised inside this process (a
    /// second handle waits up to 1 s for the first to be dropped) and across
    /// processes via Xapian's file lock (5 x 200 ms), then fail with
    /// `IndexError::Lock`.
    pub fn open_or_create(path: &Path) -> Result<Self, IndexError> {
        let guard = process_lock(path)
            .try_lock_arc_for(Duration::from_millis(1000))
            .ok_or_else(|| {
                IndexError::Lock(format!("index {} is busy in this process", path.display()))
            })?;
        let mut attempt = 0;
        loop {
            match WritableDatabase::new(path_str(path)?, DB_CREATE_OR_OPEN, 0) {
                Ok(writer) => {
                    return Ok(Self {
                        path: path.to_path_buf(),
                        writer: Some(writer),
                        reader: RefCell::new(None),
                        _guard: Some(guard),
                    })
                }
                Err(e) => {
                    let mapped = map_err(e);
                    if matches!(mapped, IndexError::Lock(_)) && attempt < 5 {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        attempt += 1;
                        continue;
                    }
                    return Err(mapped);
                }
            }
        }
    }

    fn ensure_reader(&self) -> Result<(), IndexError> {
        let mut slot = self.reader.borrow_mut();
        if slot.is_none() {
            *slot = Some(Database::new_with_path(path_str(&self.path)?, 0).map_err(map_err)?);
        }
        Ok(())
    }

    pub fn replace_document(
        &mut self,
        uid: u32,
        parts: &[(String, String)],
    ) -> Result<(), IndexError> {
        let doc = build_document(uid, parts)?;
        self.apply_document(uid, doc)
    }

    /// Apply a document built by `build_document` to the single writer.
    pub fn apply_document(&mut self, uid: u32, mut doc: Document) -> Result<(), IndexError> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| IndexError::Io("read-only handle".into()))?;
        writer
            .replace_document_with_id(uid, &mut doc)
            .map_err(map_err)?;
        Ok(())
    }

    /// Replace a whole batch. When `workers > 1` and the batch is large
    /// enough, immutable Xapian documents are built on worker threads and
    /// applied to the writer on this thread. Duplicate UIDs are reduced to
    /// their last occurrence (matching sequential semantics). In-flight
    /// documents are bounded in both count and input bytes.
    pub fn replace_documents(
        &mut self,
        docs: &[(u32, Vec<(String, String)>)],
        workers: usize,
    ) -> Result<Vec<u32>, IndexError> {
        const PARALLEL_MIN_DOCS: usize = 8;
        const IN_FLIGHT_TEXT_BUDGET: usize = 32 * 1024 * 1024;
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        if self.writer.is_none() {
            return Err(IndexError::Io("read-only handle".into()));
        }
        if workers <= 1 || docs.len() < PARALLEL_MIN_DOCS {
            return self.replace_documents_sequential(docs);
        }
        // Only the last occurrence of a UID matters; earlier duplicates are
        // skipped so completion order cannot change the final document.
        let mut last_pos: HashMap<u32, usize> = HashMap::with_capacity(docs.len());
        for (i, (uid, _)) in docs.iter().enumerate() {
            last_pos.insert(*uid, i);
        }
        let mut indices: Vec<usize> = last_pos.into_values().collect();
        indices.sort_unstable();
        let max_doc_bytes = indices
            .iter()
            .map(|&i| docs[i].1.iter().map(|(_, text)| text.len()).sum::<usize>())
            .max()
            .unwrap_or(0)
            .max(1);
        // At most `workers` docs are being built and at most `workers` are
        // queued in the channel; keep their combined input text within the
        // budget by capping the worker count for large documents.
        let by_bytes = (IN_FLIGHT_TEXT_BUDGET / max_doc_bytes.saturating_mul(2)).max(1);
        let workers = workers.min(indices.len()).min(by_bytes);
        if workers <= 1 {
            return self.replace_documents_sequential(docs);
        }
        let n = indices.len();
        let writer = self.writer.as_mut().unwrap();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| -> Result<Vec<u32>, IndexError> {
            // Both endpoints live inside the scope closure so the receiver is
            // dropped before scope joins the workers on error/unwind; blocked
            // senders then see the disconnect instead of deadlocking.
            let (tx, rx) =
                std::sync::mpsc::sync_channel::<Result<(usize, SendDocument), IndexError>>(workers);
            for _ in 0..workers {
                let tx = tx.clone();
                let next = &next;
                let indices = &indices;
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let (uid, parts) = &docs[indices[i]];
                    let res = build_document(*uid, parts).map(|doc| (i, SendDocument(doc)));
                    if tx.send(res).is_err() {
                        break;
                    }
                });
            }
            drop(tx);
            let mut applied = 0usize;
            while let Ok(item) = rx.recv() {
                let (i, SendDocument(mut doc)) = item?;
                let uid = docs[indices[i]].0;
                writer
                    .replace_document_with_id(uid, &mut doc)
                    .map_err(map_err)?;
                applied += 1;
            }
            if applied != n {
                return Err(IndexError::Io("parallel document build ended early".into()));
            }
            Ok(docs.iter().map(|(uid, _)| *uid).collect())
        })
    }

    fn replace_documents_sequential(
        &mut self,
        docs: &[(u32, Vec<(String, String)>)],
    ) -> Result<Vec<u32>, IndexError> {
        let mut indexed = Vec::with_capacity(docs.len());
        for (uid, parts) in docs {
            self.replace_document(*uid, parts)?;
            indexed.push(*uid);
        }
        Ok(indexed)
    }

    pub fn delete_document(&mut self, uid: u32) -> Result<(), IndexError> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| IndexError::Io("read-only handle".into()))?;
        writer.delete_document(&format!("Q{uid}")).map_err(map_err)
    }

    pub fn commit(&mut self) -> Result<(), IndexError> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| IndexError::Io("read-only handle".into()))?;
        writer.commit().map_err(map_err)?;
        // Drop the cached reader so the next read opens the new revision.
        *self.reader.borrow_mut() = None;
        Ok(())
    }

    pub fn term_exists(&self, term: &str) -> Result<bool, IndexError> {
        self.ensure_reader()?;
        let mut slot = self.reader.borrow_mut();
        let db = slot.as_mut().unwrap();
        db.term_exists(term).map_err(map_err)
    }
}

/// Search several mailbox databases with one parsed query.
///
/// Xapian 2.x multi-database docids are not a contiguous offset (verified:
/// shards return docids 1, 2, 4 for counts 1+2), so hits cannot be attributed
/// to a mailbox through `add_database()`. Instead the query is built once and
/// evaluated per mailbox database. Returns per-input UID lists in the order of
/// `paths`.
pub fn search_multi(
    paths: &[&Path],
    expr: &Expr,
    max_hits: u32,
) -> Result<Vec<Vec<u32>>, IndexError> {
    let n = paths.len();
    if matches!(expr, Expr::Nothing) {
        return Ok(vec![Vec::new(); n]);
    }
    let mut dbs: Vec<Database> = Vec::with_capacity(n);
    for p in paths {
        dbs.push(Database::new_with_path(path_str(p)?, 0).map_err(map_err)?);
    }
    let mut q = build_query(expr)?;
    let limit = max_hits as usize;
    let mut out: Vec<Vec<u32>> = Vec::with_capacity(n);
    let mut total: usize = 0;
    for mut db in dbs {
        let mut enq = db.new_enquire().map_err(map_err)?;
        enq.set_query(&mut q).map_err(map_err)?;
        let mut uids: BTreeSet<u32> = BTreeSet::new();
        let mut offset: usize = 0;
        loop {
            let remaining = limit + 1 - total.min(limit + 1);
            let page = remaining.min(1000) as i32;
            if page <= 0 {
                break;
            }
            let mut mset = enq.get_mset(offset as i32, page).map_err(map_err)?;
            let mut it = mset.iterator().map_err(|c| map_err(XError::Xapian(c)))?;
            let mut count: i32 = 0;
            while it.is_next().map_err(map_err)? {
                // docid == UID (see replace_document), so no document fetch.
                let uid = it.get_docid().map_err(map_err)?;
                uids.insert(uid);
                total += 1;
                count += 1;
                it.next().map_err(map_err)?;
            }
            offset += count as usize;
            if count < page {
                break;
            }
            if total > limit {
                return Err(IndexError::TooManyHits);
            }
        }
        if total > limit {
            return Err(IndexError::TooManyHits);
        }
        out.push(uids.into_iter().collect());
    }
    Ok(out)
}

impl fts_core::session::Writer for XapianDb {
    fn replace_document(&mut self, uid: u32, parts: &[(String, String)]) -> Result<(), IndexError> {
        XapianDb::replace_document(self, uid, parts)
    }
    fn replace_documents(
        &mut self,
        docs: &[(u32, Vec<(String, String)>)],
        workers: usize,
    ) -> Result<Vec<u32>, IndexError> {
        XapianDb::replace_documents(self, docs, workers)
    }
    fn commit(&mut self) -> Result<(), IndexError> {
        XapianDb::commit(self)
    }
}

impl Index for XapianDb {
    fn terms(&self, prefix: &str) -> Result<Vec<String>, IndexError> {
        self.ensure_reader()?;
        let mut slot = self.reader.borrow_mut();
        let db = slot.as_mut().unwrap();
        db.allterms_begin(prefix).map_err(map_err)
    }

    fn terms_containing(
        &self,
        prefix: &str,
        needle: &str,
        max_terms: usize,
        max_matches: usize,
    ) -> Result<(Vec<String>, usize, bool), IndexError> {
        self.ensure_reader()?;
        let mut slot = self.reader.borrow_mut();
        let db = slot.as_mut().unwrap();
        let (terms, scanned, exceeded) = db
            .terms_containing(
                prefix,
                needle,
                max_terms.min(u32::MAX as usize) as u32,
                max_matches.min(u32::MAX as usize) as u32,
            )
            .map_err(map_err)?;
        Ok((terms, scanned as usize, exceeded))
    }

    fn search(&self, expr: &Expr, max_hits: u32) -> Result<Vec<u32>, IndexError> {
        if matches!(expr, Expr::Nothing) {
            return Ok(Vec::new());
        }
        let limit = max_hits as usize;
        self.ensure_reader()?;
        let mut slot = self.reader.borrow_mut();
        let db = slot.as_mut().unwrap();
        let mut q = build_query(expr)?;
        let mut enq = db.new_enquire().map_err(map_err)?;
        enq.set_query(&mut q).map_err(map_err)?;

        let mut uids: BTreeSet<u32> = BTreeSet::new();
        let mut offset: usize = 0;
        loop {
            let remaining = limit + 1 - offset;
            let page = remaining.min(1000) as i32;
            if page <= 0 {
                break;
            }
            let mut mset = enq.get_mset(offset as i32, page).map_err(map_err)?;
            let mut it = mset.iterator().map_err(|c| map_err(XError::Xapian(c)))?;
            let mut n: i32 = 0;
            while it.is_next().map_err(map_err)? {
                let uid = it.get_docid().map_err(map_err)?;
                uids.insert(uid);
                n += 1;
                it.next().map_err(map_err)?;
            }
            offset += n as usize;
            if n < page {
                break;
            }
            if uids.len() > limit {
                return Err(IndexError::TooManyHits);
            }
        }
        if uids.len() > limit {
            return Err(IndexError::TooManyHits);
        }
        Ok(uids.into_iter().collect())
    }
}
