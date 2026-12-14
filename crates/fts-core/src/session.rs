//! Update session: accumulate document text, commit at session end and
//! advance durable state only after a successful commit.

use std::collections::HashMap;

use crate::doc::DocBuilder;
use crate::field::{Field, TEXT_PREFIX};
use crate::index::IndexError;
use crate::normalize::fold;
use crate::search::{resolve_index_threads, SearchConfig};
use crate::state::State;

pub enum Part<'a> {
    Header { name: &'a str },
    MimeHeader { name: &'a str },
    Body { content_type: &'a str, disposition: Option<&'a str>, binary: bool },
}

pub trait Writer {
    fn replace_document(&mut self, uid: u32, parts: &[(String, String)]) -> Result<(), IndexError>;
    /// Replace a whole batch of finished documents. The default implementation
    /// writes them sequentially; backends may build documents in parallel.
    fn replace_documents(
        &mut self,
        docs: &[(u32, Vec<(String, String)>)],
        _workers: usize,
    ) -> Result<Vec<u32>, IndexError> {
        let mut indexed = Vec::with_capacity(docs.len());
        for (uid, parts) in docs {
            self.replace_document(*uid, parts)?;
            indexed.push(*uid);
        }
        Ok(indexed)
    }
    fn commit(&mut self) -> Result<(), IndexError>;
}

fn state_err(e: crate::state::StateError) -> IndexError {
    IndexError::Io(e.to_string())
}

pub struct UpdateSession<W: Writer> {
    writer: W,
    cfg: SearchConfig,
    guid: String,
    current: Option<DocBuilder>,
    done: Vec<(u32, Vec<(String, String)>)>,
    expunged: Vec<u32>,
    part_token: u64,
    prefix_tokens: HashMap<String, u64>,
    header_name_indexed: bool,
    cap_exceeded: bool,
    max_bytes: usize,
    buffered_bytes: usize,
}

impl<W: Writer> UpdateSession<W> {
    pub fn new(writer: W, cfg: SearchConfig, guid: String) -> Self {
        let max_bytes = cfg.session_max_bytes;
        Self {
            writer,
            cfg,
            guid,
            current: None,
            done: Vec::new(),
            expunged: Vec::new(),
            part_token: 0,
            prefix_tokens: HashMap::new(),
            header_name_indexed: false,
            cap_exceeded: false,
            max_bytes,
            buffered_bytes: 0,
        }
    }

    pub fn writer(&self) -> &W {
        &self.writer
    }

    pub fn writer_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// True if any append in this session hit the per-document byte cap.
    pub fn cap_exceeded(&self) -> bool {
        self.cap_exceeded
    }

    pub fn want(&self, part: &Part) -> bool {
        match part {
            // Header names and values (including unknown and MIME headers)
            // always feed the combined SEARCH TEXT field; index_unknown_headers
            // only controls the separate per-header query field.
            Part::Header { .. } | Part::MimeHeader { .. } => true,
            Part::Body { content_type, disposition, binary } => {
                if *binary {
                    return false;
                }
                let ct = content_type.to_ascii_lowercase();
                if ct.starts_with("text/") || ct.starts_with("message/") {
                    return true;
                }
                match disposition {
                    Some(d) => {
                        let l = d.to_ascii_lowercase();
                        l.contains("filename=") || l.contains("attachment")
                    }
                    None => false,
                }
            }
        }
    }

    pub fn begin_doc(&mut self, uid: u32) {
        self.finish_doc();
        self.current = Some(DocBuilder::new(uid));
        self.prefix_tokens.clear();
        self.part_token = self.part_token.wrapping_add(1);
        self.header_name_indexed = false;
    }

    /// Start a new build key (header value or body part). Text of a later
    /// part must not be concatenated with an earlier part, or Xapian would
    /// index a term across the boundary that no real text contains.
    pub fn begin_part(&mut self) {
        self.part_token = self.part_token.wrapping_add(1);
        self.header_name_indexed = false;
    }

    /// Start a header (or MIME part header) build key. The header name itself
    /// is part of SEARCH TEXT semantics, so index it before the value arrives.
    pub fn begin_header_part(&mut self, name: &str) {
        self.begin_part();
        self.index_header_name(name);
    }

    fn index_header_name(&mut self, name: &str) {
        if self.header_name_indexed {
            return;
        }
        let folded = fold(name);
        self.push_text(TEXT_PREFIX, &folded);
        self.push_text(TEXT_PREFIX, " ");
        self.header_name_indexed = true;
    }

    pub fn finish_doc(&mut self) {
        if let Some(doc) = self.current.take() {
            let uid = doc.uid();
            let parts = doc.finish();
            self.buffered_bytes += parts.iter().map(|(_, text)| text.len()).sum::<usize>();
            self.done.push((uid, parts));
        }
    }

    /// Bytes of finished documents currently waiting for the next commit.
    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    /// True once the buffered finished documents reach the session budget.
    pub fn budget_exceeded(&self) -> bool {
        self.buffered_bytes >= self.max_bytes
    }

    pub fn append(&mut self, part: &Part, data: &[u8]) {
        if !self.want(part) {
            return;
        }
        if self.current.is_none() {
            return;
        }
        match part {
            Part::Header { name } | Part::MimeHeader { name } => self.index_header_name(name),
            Part::Body { .. } => {}
        }
        let prefixes: Vec<String> = match part {
            Part::Header { name } => {
                let mut v = vec![TEXT_PREFIX.to_string()];
                let field = Field::from_header(name);
                if self.cfg.index_unknown_headers || !matches!(field, Field::Header(_)) {
                    v.push(field.prefix());
                }
                v
            }
            Part::MimeHeader { .. } => vec![TEXT_PREFIX.to_string()],
            Part::Body { .. } => vec!["B".to_string()],
        };
        let text = fold(&String::from_utf8_lossy(data));
        for p in prefixes {
            self.push_text(&p, &text);
        }
    }

    fn push_text(&mut self, prefix: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        let Some(doc) = self.current.as_mut() else {
            return;
        };
        if self.prefix_tokens.get(prefix).copied() != Some(self.part_token) {
            if doc.has_prefix(prefix) {
                let _ = doc.append(prefix, " ");
            }
            self.prefix_tokens.insert(prefix.to_string(), self.part_token);
        }
        let mut rest = text;
        while !rest.is_empty() {
            let mut end = rest.len().min(64 * 1024);
            while end > 0 && !rest.is_char_boundary(end) {
                end -= 1;
            }
            if end == 0 {
                break;
            }
            let (chunk, tail) = rest.split_at(end);
            if !doc.append(prefix, chunk) {
                self.cap_exceeded = true;
                break;
            }
            rest = tail;
        }
    }

    pub fn expunge(&mut self, uid: u32) {
        self.expunged.push(uid);
    }

    pub fn flush(&mut self, state: &mut State) -> Result<(), IndexError> {
        self.finish_doc();
        self.flush_done(state)
    }

    /// Commit if the buffered finished documents reached the session budget.
    /// The open (unfinished) document stays untouched in the session.
    pub fn flush_if_over_budget(&mut self, state: &mut State) -> Result<bool, IndexError> {
        if !self.budget_exceeded() {
            return Ok(false);
        }
        self.flush_done(state)?;
        Ok(true)
    }

    /// Commit finished documents and queued expunges. Does not finish the
    /// document currently being built.
    pub fn flush_done(&mut self, state: &mut State) -> Result<(), IndexError> {
        let docs = std::mem::take(&mut self.done);
        let expunged = std::mem::take(&mut self.expunged);
        self.buffered_bytes = 0;
        if docs.is_empty() && expunged.is_empty() {
            return Ok(());
        }
        let workers = resolve_index_threads(self.cfg.index_threads);
        let indexed = self.writer.replace_documents(&docs, workers)?;
        self.writer.commit()?;
        let expunged: Vec<u32> = expunged.into_iter().filter(|u| !indexed.contains(u)).collect();
        // A tombstone for a re-indexed UID must be gone before the UID counts
        // as covered; the reverse order could later delete the live document.
        state.clear_expunges(&self.guid, &indexed).map_err(state_err)?;
        state.mark_committed(&self.guid, &indexed, &expunged).map_err(state_err)?;
        state.enqueue_expunges(&self.guid, &expunged).map_err(state_err)?;
        Ok(())
    }
}
