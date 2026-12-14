//! Lookup orchestration: plan a level, run the index query, route results to
//! definite/maybe sets.

use crate::index::{Index, IndexError};
use crate::search::{plan_level, Plan, SearchArg, SearchConfig};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LookupOutcome {
    pub claimed: Vec<usize>,
    pub definite: Vec<u32>,
    pub maybe: Vec<u32>,
}

/// Non-fatal events a caller may want to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupNote {
    None,
    /// More hits than `max_hits`; the level fell back to Dovecot's scan.
    TooManyHits,
}

fn sort_dedup(mut uids: Vec<u32>) -> Vec<u32> {
    uids.sort_unstable();
    uids.dedup();
    uids
}

pub fn run_lookup(
    args: &[SearchArg],
    and_args: bool,
    index: &dyn Index,
    cfg: &SearchConfig,
) -> Result<LookupOutcome, IndexError> {
    Ok(run_lookup_with(args, and_args, index, cfg)?.0)
}

/// Like `run_lookup`, plus a note when the hit limit forced a fallback.
pub fn run_lookup_with(
    args: &[SearchArg],
    and_args: bool,
    index: &dyn Index,
    cfg: &SearchConfig,
) -> Result<(LookupOutcome, LookupNote), IndexError> {
    let (expr, claimed, to_definite) = match plan_level(args, and_args, index, cfg) {
        Plan::Fallback => return Ok((LookupOutcome::default(), LookupNote::None)),
        Plan::Definite { expr, claimed } => (expr, claimed, true),
        Plan::Maybe { expr, claimed } => (expr, claimed, false),
    };
    match index.search(&expr, cfg.max_hits) {
        Ok(uids) => {
            let uids = sort_dedup(uids);
            let outcome = if to_definite {
                LookupOutcome { claimed, definite: uids, maybe: Vec::new() }
            } else {
                LookupOutcome { claimed, definite: Vec::new(), maybe: uids }
            };
            Ok((outcome, LookupNote::None))
        }
        Err(IndexError::TooManyHits) => Ok((LookupOutcome::default(), LookupNote::TooManyHits)),
        Err(e) => Err(e),
    }
}
