//! Indexed fields and their term prefixes.

/// Combined field for SEARCH TEXT: header names/values (including MIME part
/// headers and unknown headers) plus the body field `B` at query time.
pub const TEXT_PREFIX: &str = "X";

/// FNV-1a 64-bit hash (deterministic across processes and Rust versions).
pub fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Field {
    Subject,
    From,
    To,
    Cc,
    Bcc,
    MessageId,
    ListId,
    Body,
    Header(String),
}

impl Field {
    pub fn prefix(&self) -> String {
        match self {
            Field::Subject => "S".to_string(),
            Field::From => "A".to_string(),
            Field::To => "T".to_string(),
            Field::Cc => "C".to_string(),
            Field::Bcc => "D".to_string(),
            Field::MessageId => "M".to_string(),
            Field::ListId => "L".to_string(),
            Field::Body => "B".to_string(),
            Field::Header(name) => format!("h{:08x}", (fnv1a64(name) >> 32) as u32),
        }
    }

    pub fn from_header(name: &str) -> Field {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "subject" => Field::Subject,
            "from" => Field::From,
            "to" => Field::To,
            "cc" => Field::Cc,
            "bcc" => Field::Bcc,
            "message-id" => Field::MessageId,
            "list-id" => Field::ListId,
            _ => Field::Header(lower),
        }
    }
}
