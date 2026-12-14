//! Bounded per-document text accumulation.

pub const MAX_DOC_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DocBuilder {
    uid: u32,
    parts: Vec<(String, String)>,
    bytes: usize,
}

impl DocBuilder {
    pub fn new(uid: u32) -> Self {
        Self { uid, parts: Vec::new(), bytes: 0 }
    }

    pub fn uid(&self) -> u32 {
        self.uid
    }

    pub fn is_full(&self) -> bool {
        self.bytes >= MAX_DOC_BYTES
    }

    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.parts.iter().any(|(p, t)| p == prefix && !t.is_empty())
    }

    /// Append text under a term prefix. Returns false when the cap would be
    /// exceeded (the text is dropped).
    pub fn append(&mut self, prefix: &str, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        if self.bytes + text.len() > MAX_DOC_BYTES {
            return false;
        }
        self.bytes += text.len();
        if let Some((_, buf)) = self.parts.iter_mut().find(|(p, _)| p == prefix) {
            buf.push_str(text);
        } else {
            self.parts.push((prefix.to_string(), text.to_string()));
        }
        true
    }

    pub fn finish(self) -> Vec<(String, String)> {
        self.parts
    }
}
