//! Backend state and update-session orchestration (no FFI here).

use std::path::{Path, PathBuf};

use fts_core::index::{Expr, Index, IndexError};
use fts_core::lookup::{run_lookup_with, LookupNote, LookupOutcome};
use fts_core::search::{plan_level, Plan, SearchArg, SearchConfig};
use fts_core::session::{Part, UpdateSession};
use fts_core::state::{Ensure, State, StateError, DB_VERSION};
use xapian_index::{search_multi, XapianDb};

pub const DIR_NAME: &str = "xapian-rs";

pub fn valid_guid(g: &str) -> bool {
    g.len() == 32 && g.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub struct Backend {
    pub cfg: SearchConfig,
    pub root: PathBuf,
    pub state: State,
}

impl Backend {
    pub fn open(cfg: SearchConfig, verbose: u32, index_root: &Path) -> Result<Backend, String> {
        let root = index_root.join(DIR_NAME);
        if verbose > 0 {
            crate::log(0, &format!("fts-xapian-rs: using index root {}", root.display()));
        }
        std::fs::create_dir_all(&root).map_err(|e| format!("mkdir {}: {e}", root.display()))?;
        let state = State::open(&root.join("state.db")).map_err(|e| e.to_string())?;
        Ok(Backend { cfg, root, state })
    }

    pub fn db_path(&self, guid: &str) -> PathBuf {
        self.root.join(format!("db_{guid}"))
    }

    pub fn last_uid(&self, guid: &str, uidvalidity: u32) -> Result<u32, StateError> {
        if !valid_guid(guid) {
            return Ok(0);
        }
        match self.state.mailbox(guid)? {
            Some(row) if row.uidvalidity == uidvalidity && row.db_version == DB_VERSION => {
                Ok(row.last_indexed_uid)
            }
            _ => Ok(0),
        }
    }

    pub fn lookup(
        &mut self,
        guid: &str,
        uidvalidity: u32,
        args: &[SearchArg],
        and_args: bool,
    ) -> Result<LookupOutcome, IndexError> {
        if !valid_guid(guid) {
            return Err(IndexError::Io("invalid mailbox guid".into()));
        }
        let row = self
            .state
            .mailbox(guid)
            .map_err(|e| IndexError::Io(e.to_string()))?;
        match row {
            Some(r) if r.uidvalidity == uidvalidity && r.db_version == DB_VERSION => {}
            _ => return Ok(LookupOutcome::default()),
        }
        let path = self.db_path(guid);
        if !path.exists() {
            return Err(IndexError::Corrupt(format!(
                "index database missing for {guid}"
            )));
        }
        let db = XapianDb::open(&path)?;
        let (outcome, note) = run_lookup_with(args, and_args, &db, &self.cfg)?;
        if note == LookupNote::TooManyHits {
            crate::log(1, &format!(
                "fts-xapian-rs: more than max_hits matches in mailbox {guid}, falling back to scan"
            ));
        }
        Ok(outcome)
    }

    pub fn lookup_multi(
        &mut self,
        boxes: &[(String, u32)],
        args: &[SearchArg],
        and_args: bool,
    ) -> Result<Vec<LookupOutcome>, IndexError> {
        let n = boxes.len();
        let mut outcomes: Vec<LookupOutcome> = vec![LookupOutcome::default(); n];
        let mut active: Vec<(usize, PathBuf)> = Vec::new();
        let mut dbs: Vec<XapianDb> = Vec::new();
        for (i, (guid, uidvalidity)) in boxes.iter().enumerate() {
            if !valid_guid(guid) {
                return Err(IndexError::Io("invalid mailbox guid".into()));
            }
            let row = self
                .state
                .mailbox(guid)
                .map_err(|e| IndexError::Io(e.to_string()))?;
            match row {
                Some(r) if r.uidvalidity == *uidvalidity && r.db_version == DB_VERSION => {}
                _ => continue,
            }
            let path = self.db_path(guid);
            if !path.exists() {
                return Err(IndexError::Corrupt(format!(
                    "index database missing for {guid}"
                )));
            }
            let db = XapianDb::open(&path)?;
            active.push((i, path));
            dbs.push(db);
        }
        if active.is_empty() {
            return Ok(outcomes);
        }
        struct UnionTerms<'a>(&'a [XapianDb]);
        impl Index for UnionTerms<'_> {
            fn terms(&self, prefix: &str) -> Result<Vec<String>, IndexError> {
                let mut set = std::collections::BTreeSet::new();
                for db in self.0 {
                    for t in db.terms(prefix)? {
                        set.insert(t);
                    }
                }
                Ok(set.into_iter().collect())
            }
            fn search(&self, _e: &Expr, _m: u32) -> Result<Vec<u32>, IndexError> {
                Err(IndexError::Io("unused".into()))
            }
        }
        let plan = plan_level(args, and_args, &UnionTerms(&dbs), &self.cfg);
        drop(dbs);
        let (expr, claimed, definite) = match plan {
            Plan::Fallback => return Ok(outcomes),
            Plan::Definite { expr, claimed } => (expr, claimed, true),
            Plan::Maybe { expr, claimed } => (expr, claimed, false),
        };
        let paths: Vec<&Path> = active.iter().map(|(_, p)| p.as_path()).collect();
        let per_box = match search_multi(&paths, &expr, self.cfg.max_hits) {
            Ok(v) => v,
            Err(IndexError::TooManyHits) => {
                crate::log(1, "fts-xapian-rs: lookup_multi exceeded max_hits, falling back to scan");
                return Ok(vec![LookupOutcome::default(); n]);
            }
            Err(e) => return Err(e),
        };
        for (k, (orig, _)) in active.iter().enumerate() {
            let uids = &per_box[k];
            let mut o = LookupOutcome { claimed: claimed.clone(), definite: Vec::new(), maybe: Vec::new() };
            if definite {
                o.definite = uids.clone();
            } else {
                o.maybe = uids.clone();
            }
            outcomes[*orig] = o;
        }
        Ok(outcomes)
    }

    /// Drops indexes only for mailboxes visible in the invoking namespace;
    /// state rows of other mailboxes (e.g. shared mailboxes owned elsewhere)
    /// are left alone.
    pub fn rescan(&mut self, visible: &[String]) -> Result<(), IndexError> {
        let boxes = self
            .state
            .known_mailboxes()
            .map_err(|e| IndexError::Io(e.to_string()))?;
        for guid in boxes {
            if !visible.iter().any(|v| v == &guid) {
                continue;
            }
            if valid_guid(&guid) {
                let path = self.db_path(&guid);
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(IndexError::Io(format!("remove {}: {e}", path.display()))),
                }
            }
            self.state
                .forget_mailbox(&guid)
                .map_err(|e| IndexError::Io(e.to_string()))?;
        }
        Ok(())
    }

    pub fn optimize(&mut self) -> Result<(), IndexError> {
        let boxes = self
            .state
            .known_mailboxes()
            .map_err(|e| IndexError::Io(e.to_string()))?;
        let mut first_err: Option<IndexError> = None;
        for guid in boxes {
            if !valid_guid(&guid) {
                continue;
            }
            loop {
                // Peek first: rows are removed only after the Xapian commit,
                // so a crash or error never loses a tombstone.
                let uids = self
                    .state
                    .peek_expunges(&guid, 1000)
                    .map_err(|e| IndexError::Io(e.to_string()))?;
                if uids.is_empty() {
                    break;
                }
                let path = self.db_path(&guid);
                let res: Result<(), IndexError> = (|| {
                    let mut db = XapianDb::open_or_create(&path)?;
                    for uid in &uids {
                        db.delete_document(*uid)?;
                    }
                    db.commit()
                })();
                if let Err(e) = res {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    break;
                }
                self.state
                    .clear_expunges(&guid, &uids)
                    .map_err(|e| IndexError::Io(e.to_string()))?;
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

pub enum OwnedPart {
    Header(String),
    MimeHeader(String),
    Body { content_type: String, disposition: Option<String>, binary: bool },
}

impl OwnedPart {
    fn as_part(&self) -> Part<'_> {
        match self {
            OwnedPart::Header(name) => Part::Header { name },
            OwnedPart::MimeHeader(name) => Part::MimeHeader { name },
            OwnedPart::Body { content_type, disposition, binary } => Part::Body {
                content_type,
                disposition: disposition.as_deref(),
                binary: *binary,
            },
        }
    }
}

struct SessionState {
    guid: String,
    uidvalidity: u32,
    session: UpdateSession<XapianDb>,
}

pub struct UpdateCtx {
    backend: *mut Backend,
    session: Option<SessionState>,
    part: Option<OwnedPart>,
    cur_uid: Option<u32>,
    failed: bool,
}

impl UpdateCtx {
    pub fn new(backend: *mut Backend) -> Self {
        Self { backend, session: None, part: None, cur_uid: None, failed: false }
    }

    fn backend(&mut self) -> &mut Backend {
        unsafe { &mut *self.backend }
    }

    fn flush(&mut self) -> Result<(), IndexError> {
        if let Some(mut s) = self.session.take() {
            let b = self.backend();
            s.session.flush(&mut b.state)
        } else {
            Ok(())
        }
    }

    pub fn set_mailbox(&mut self, guid: Option<&str>, uidvalidity: u32, unset: bool) {
        if unset || guid.is_none() {
            if let Err(e) = self.flush() {
                self.failed = true;
                crate::log(2, &format!("fts-xapian-rs: flush failed: {e}"));
            }
            if !unset {
                self.failed = true;
            }
            return;
        }
        let g = guid.unwrap();
        if !valid_guid(g) {
            self.failed = true;
            crate::log(2, "fts-xapian-rs: invalid mailbox guid");
            return;
        }
        if let Some(s) = &self.session {
            if s.guid == g && s.uidvalidity == uidvalidity {
                return;
            }
        }
        if let Err(e) = self.flush() {
            self.failed = true;
            crate::log(2, &format!("fts-xapian-rs: flush failed: {e}"));
        }
        let b = self.backend();
        match b.state.ensure_mailbox(g, uidvalidity, DB_VERSION) {
            Ok(Ensure::Ok(row)) => {
                // State claims indexed UIDs but the database directory is gone
                // (e.g. lost files, partial restore): reset and rebuild instead
                // of silently opening an empty DB behind a live watermark.
                if row.last_indexed_uid > 0 && !b.db_path(g).exists() {
                    crate::log(1, &format!(
                        "fts-xapian-rs: index database for {g} is missing, resetting for rebuild"
                    ));
                    if let Err(e) = b.state.forget_mailbox(g) {
                        self.failed = true;
                        crate::log(2, &format!("fts-xapian-rs: state error: {e}"));
                        return;
                    }
                    if let Err(e) = b.state.ensure_mailbox(g, uidvalidity, DB_VERSION) {
                        self.failed = true;
                        crate::log(2, &format!("fts-xapian-rs: state error: {e}"));
                        return;
                    }
                    // Dovecot already selected this update batch based on
                    // the old watermark; a partial batch would make the new
                    // watermark skip the missing older UIDs. Fail this
                    // session so the next index/search starts from UID 0.
                    self.failed = true;
                    return;
                }
            }
            Ok(Ensure::Reset) => {
                crate::log(0, &format!("fts-xapian-rs: resetting index for mailbox {g}"));
                let p = b.db_path(g);
                if let Err(e) = std::fs::remove_dir_all(&p) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        self.failed = true;
                        crate::log(2, &format!("fts-xapian-rs: cannot remove stale index {}: {e}", p.display()));
                        return;
                    }
                }
            }
            Err(e) => {
                self.failed = true;
                crate::log(2, &format!("fts-xapian-rs: state error: {e}"));
                return;
            }
        }
        let p = b.db_path(g);
        let db = match XapianDb::open_or_create(&p) {
            Ok(db) => db,
            Err(IndexError::Corrupt(msg)) => {
                crate::log(2, &format!("fts-xapian-rs: corrupt index for {g}, resetting for rebuild: {msg}"));
                if let Err(e) = std::fs::remove_dir_all(&p) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        self.failed = true;
                        crate::log(2, &format!("fts-xapian-rs: cannot remove corrupt index {}: {e}", p.display()));
                        return;
                    }
                }
                if let Err(e) = b.state.forget_mailbox(g) {
                    self.failed = true;
                    crate::log(2, &format!("fts-xapian-rs: state error: {e}"));
                    return;
                }
                if let Err(e) = b.state.ensure_mailbox(g, uidvalidity, DB_VERSION) {
                    self.failed = true;
                    crate::log(2, &format!("fts-xapian-rs: state error: {e}"));
                    return;
                }
                // Same as missing-db reset: fail this batch so the next
                // session indexes from UID 0 instead of advancing past the
                // lost documents.
                self.failed = true;
                return;
            }
            Err(e) => {
                self.failed = true;
                crate::log(2, &format!("fts-xapian-rs: open failed: {e}"));
                return;
            }
        };
        let cfg = b.cfg.clone();
        self.cur_uid = None;
        self.session = Some(SessionState {
            guid: g.to_string(),
            uidvalidity,
            session: UpdateSession::new(db, cfg, g.to_string()),
        });
    }

    pub fn expunge(&mut self, uid: u32) {
        if let Some(s) = self.session.as_mut() {
            s.session.expunge(uid);
        }
    }

    pub fn set_build_key(
        &mut self,
        uid: u32,
        kind: i32,
        hdr: Option<&str>,
        ctype: Option<&str>,
        disp: Option<&str>,
    ) -> bool {
        if self.failed {
            return false;
        }
        if self.session.is_none() {
            return false;
        }
        if self.cur_uid != Some(uid) {
            if let Some(s) = self.session.as_mut() {
                s.session.begin_doc(uid);
            }
            self.cur_uid = Some(uid);
            // Long-lived update contexts (direct indexing) may stay open for
            // many mails; commit early once the finished documents reach the
            // session budget so memory stays bounded.
            let over = self
                .session
                .as_ref()
                .is_some_and(|s| s.session.budget_exceeded());
            if over {
                let backend = self.backend;
                let b = unsafe { &mut *backend };
                if let Some(s) = self.session.as_mut() {
                    match s.session.flush_if_over_budget(&mut b.state) {
                        Ok(true) => crate::log(
                            0,
                            "fts-xapian-rs: session buffer budget reached, committed early",
                        ),
                        Ok(false) => {}
                        Err(e) => {
                            self.failed = true;
                            crate::log(2, &format!("fts-xapian-rs: early flush failed: {e}"));
                            return false;
                        }
                    }
                }
            }
        }
        let part = match kind {
            0 => OwnedPart::Header(hdr.unwrap_or("").to_string()),
            1 => OwnedPart::MimeHeader(hdr.unwrap_or("").to_string()),
            2 => OwnedPart::Body {
                content_type: ctype.unwrap_or("text/plain").to_string(),
                disposition: disp.map(|v| v.to_string()),
                binary: false,
            },
            3 => OwnedPart::Body {
                content_type: ctype.unwrap_or("").to_string(),
                disposition: disp.map(|v| v.to_string()),
                binary: true,
            },
            _ => {
                self.part = None;
                return false;
            }
        };
        let want = match self.session.as_mut() {
            Some(s) => match &part {
                OwnedPart::Header(name) | OwnedPart::MimeHeader(name) => {
                    s.session.begin_header_part(name);
                    true
                }
                OwnedPart::Body { .. } => {
                    s.session.begin_part();
                    s.session.want(&part.as_part())
                }
            },
            None => false,
        };
        if want {
            self.part = Some(part);
        } else {
            self.part = None;
        }
        want
    }

    pub fn build_more(&mut self, data: &[u8]) {
        if self.failed {
            return;
        }
        if let (Some(s), Some(p)) = (self.session.as_mut(), self.part.as_ref()) {
            s.session.append(&p.as_part(), data);
        }
    }

    pub fn deinit(mut self) -> bool {
        if let Some(s) = &self.session {
            if s.session.cap_exceeded() {
                crate::log(1, "fts-xapian-rs: document exceeded the 8 MB text cap, remainder dropped");
            }
        }
        if let Err(e) = self.flush() {
            self.failed = true;
            crate::log(2, &format!("fts-xapian-rs: update flush failed: {e}"));
        }
        !self.failed
    }
}
