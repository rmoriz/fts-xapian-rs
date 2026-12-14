//! Query planning: flat Dovecot search args at one boolean level -> Expr +
//! definite/maybe/fallback classification.

use std::time::{Duration, Instant};

use crate::field::{Field, TEXT_PREFIX};
use crate::index::{expr_and, expr_or, Expr, Index};
use crate::normalize::fold;

/// Xapian's maximum term length in bytes.
pub const MAX_TERM_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    Text,
    Body,
    Header,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchArg {
    pub kind: ArgKind,
    pub header: Option<String>,
    pub value: String,
    pub negated: bool,
}

/// Default for how much finished document text an update session buffers
/// before it commits early (bounds memory of long-lived update contexts).
pub const DEFAULT_SESSION_MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchConfig {
    pub partial: usize,
    pub substring_max_terms: usize,
    pub substring_budget_ms: u64,
    pub substring_max_matches: usize,
    pub max_hits: u32,
    /// Index unknown headers under their hash prefix (fast SEARCH HEADER on
    /// arbitrary headers; off by default to keep the index small).
    pub index_unknown_headers: bool,
    /// Buffer budget of one update session in bytes; when exceeded the
    /// session commits its finished documents and starts a fresh buffer.
    pub session_max_bytes: usize,
    /// Worker threads for parallel document building during a batch flush.
    /// 0 = auto (available parallelism), 1 = sequential.
    pub index_threads: usize,
}

/// Resolve the configured `index_threads` value: 0 means auto, otherwise
/// return the configured positive count.
pub fn resolve_index_threads(setting: usize) -> usize {
    if setting == 0 {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
    } else {
        setting
    }
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            partial: 3,
            substring_max_terms: 10_000_000,
            substring_budget_ms: 5_000,
            substring_max_matches: 10_000,
            max_hits: 100_000,
            index_unknown_headers: false,
            session_max_bytes: DEFAULT_SESSION_MAX_BYTES,
            index_threads: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Definite { expr: Expr, claimed: Vec<usize> },
    Maybe { expr: Expr, claimed: Vec<usize> },
    Fallback,
}

/// Split value on whitespace, fold and validate each token.
/// Returns None if any token is not representable as an alphanumeric term.
///
/// Wildcards (`*`) are NOT interpreted: Dovecot's own non-FTS search treats
/// them as literal characters (verified by the differential test), so tokens
/// containing them fall back to Dovecot's scan to keep results identical.
pub fn parse_tokens(value: &str) -> Option<Vec<String>> {
    // Dovecot's search key keeps leading/trailing whitespace; a padded key is
    // not a plain single word -> let Dovecot scan instead of claiming a word.
    if value != value.trim() {
        return None;
    }
    let mut out = Vec::new();
    for raw in value.split_whitespace() {
        let folded = fold(raw);
        if folded.is_empty() || folded.len() > MAX_TERM_BYTES {
            return None;
        }
        if !folded.chars().all(|c| c.is_alphanumeric()) {
            return None;
        }
        out.push(folded);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn plan_level(
    args: &[SearchArg],
    and_args: bool,
    index: &dyn Index,
    cfg: &SearchConfig,
) -> Plan {
    let deadline = Instant::now() + Duration::from_millis(cfg.substring_budget_ms);
    let mut scanned: usize = 0;
    // (original index, single-token arg, expr)
    let mut handled: Vec<(usize, bool, Expr)> = Vec::new();

    for (i, arg) in args.iter().enumerate() {
        if arg.negated {
            continue;
        }
        let prefixes: Vec<String> = match arg.kind {
            ArgKind::Other => continue,
            ArgKind::Body => vec!["B".to_string()],
            // SEARCH TEXT = all header names/values (incl. MIME and unknown
            // headers) in the combined X field plus the body field B.
            ArgKind::Text => vec![TEXT_PREFIX.to_string(), "B".to_string()],
            ArgKind::Header => {
                let Some(name) = arg.header.as_deref() else {
                    continue;
                };
                let field = Field::from_header(name);
                if !cfg.index_unknown_headers && matches!(field, Field::Header(_)) {
                    continue;
                }
                vec![field.prefix()]
            }
        };
        let Some(tokens) = parse_tokens(&arg.value) else {
            continue;
        };

        let mut token_exprs: Vec<Expr> = Vec::new();
        let mut ok = true;
        for tok in &tokens {
            if Instant::now() > deadline || scanned > cfg.substring_max_terms {
                ok = false;
                break;
            }
            let mut hits: Vec<Expr> = Vec::new();
            for p in &prefixes {
                if !ok || Instant::now() > deadline || scanned > cfg.substring_max_terms {
                    ok = false;
                    break;
                }
                let remaining = cfg.substring_max_terms.saturating_sub(scanned);
                match index.terms_containing(
                    p,
                    tok.as_str(),
                    remaining,
                    cfg.substring_max_matches,
                ) {
                    Ok((found, used, exceeded)) => {
                        scanned += used;
                        if exceeded {
                            ok = false;
                            break;
                        }
                        for t in found {
                            hits.push(Expr::Term { prefix: p.clone(), term: t });
                        }
                    }
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                break;
            }
            token_exprs.push(expr_or(hits));
        }
        if !ok {
            continue;
        }
        let single = tokens.len() == 1;
        let expr = if single {
            token_exprs.into_iter().next().unwrap()
        } else {
            expr_and(token_exprs)
        };
        handled.push((i, single, expr));
    }

    if handled.is_empty() {
        return Plan::Fallback;
    }
    let claimed: Vec<usize> = handled.iter().map(|(i, _, _)| *i).collect();
    let all_single = handled.iter().all(|(_, s, _)| *s);
    let exprs: Vec<Expr> = handled.into_iter().map(|(_, _, e)| e).collect();
    let expr = if and_args { expr_and(exprs) } else { expr_or(exprs) };
    if all_single {
        Plan::Definite { expr, claimed }
    } else {
        Plan::Maybe { expr, claimed }
    }
}
