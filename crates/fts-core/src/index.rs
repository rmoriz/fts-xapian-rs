//! Backend-agnostic query expressions and the Index trait.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Term { prefix: String, term: String },
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    #[error("index locked: {0}")]
    Lock(String),
    #[error("index corrupt: {0}")]
    Corrupt(String),
    #[error("too many hits")]
    TooManyHits,
    #[error("index io: {0}")]
    Io(String),
}

pub trait Index {
    /// All terms under `prefix` (sorted).
    fn terms(&self, prefix: &str) -> Result<Vec<String>, IndexError>;
    /// Terms under `prefix` whose text after the prefix contains `needle`.
    /// `max_terms` bounds how many terms may be examined (0: examine none and
    /// only report whether the prefix has any terms); `max_matches` bounds
    /// how many matching terms are collected. Returns
    /// (matching terms, number of terms examined, budget exceeded).
    fn terms_containing(
        &self,
        prefix: &str,
        needle: &str,
        max_terms: usize,
        max_matches: usize,
    ) -> Result<(Vec<String>, usize, bool), IndexError> {
        let terms = self.terms(prefix)?;
        if terms.is_empty() {
            return Ok((Vec::new(), 0, false));
        }
        if max_terms == 0 {
            return Ok((Vec::new(), 0, true));
        }
        let mut hits = Vec::new();
        let mut scanned = 0usize;
        for t in terms {
            if scanned >= max_terms {
                return Ok((hits, scanned, true));
            }
            scanned += 1;
            let text = t.strip_prefix(prefix).unwrap_or(&t);
            if text.contains(needle) {
                if hits.len() >= max_matches {
                    return Ok((hits, scanned, true));
                }
                hits.push(t);
            }
        }
        Ok((hits, scanned, false))
    }
    /// Matching UIDs sorted and deduplicated; TooManyHits when > max_hits.
    fn search(&self, expr: &Expr, max_hits: u32) -> Result<Vec<u32>, IndexError>;
}

/// Disjunction with `Nothing` simplification and flattening of nested Ors.
pub fn expr_or(mut exprs: Vec<Expr>) -> Expr {
    let mut out: Vec<Expr> = Vec::new();
    for e in exprs.drain(..) {
        match e {
            Expr::Nothing => {}
            Expr::Or(inner) => out.extend(inner),
            other => out.push(other),
        }
    }
    match out.len() {
        0 => Expr::Nothing,
        1 => out.pop().unwrap(),
        _ => Expr::Or(out),
    }
}

/// Conjunction with `Nothing` simplification and flattening of nested Ands.
pub fn expr_and(mut exprs: Vec<Expr>) -> Expr {
    if exprs.is_empty() || exprs.iter().any(|e| matches!(e, Expr::Nothing)) {
        return Expr::Nothing;
    }
    let mut out: Vec<Expr> = Vec::new();
    for e in exprs.drain(..) {
        match e {
            Expr::And(inner) => out.extend(inner),
            other => out.push(other),
        }
    }
    match out.len() {
        0 => Expr::Nothing,
        1 => out.pop().unwrap(),
        _ => Expr::And(out),
    }
}
