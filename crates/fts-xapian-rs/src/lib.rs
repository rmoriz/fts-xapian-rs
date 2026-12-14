//! Dovecot plugin entry points and the Rust side of the C shim ABI.
//!
//! All `extern "C"` functions here are called from the C shim (`shim.c`),
//! which guarantees the pointer preconditions; the `# Safety` sections are
//! therefore documented once here instead of per function.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr;
use std::slice;

pub mod backend;

use backend::{Backend, UpdateCtx};
use fts_core::lookup::LookupOutcome;
use fts_core::search::{ArgKind, SearchArg, SearchConfig, DEFAULT_SESSION_MAX_BYTES};

extern "C" {
    fn rs_shim_plugin_init(module: *mut c_void);
    fn rs_shim_plugin_deinit();
    fn rs_log(level: c_int, msg: *const c_char);
}

pub(crate) fn log(level: i32, msg: &str) {
    if let Ok(c) = CString::new(msg) {
        unsafe { rs_log(level, c.as_ptr()) }
    }
}

/// Run an FFI entry body, catch any panic and log it. A panic must never
/// unwind across `extern "C"`.
fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            log(2, "fts-xapian-rs: panic in FFI entry point");
            default
        }
    }
}

#[repr(transparent)]
pub struct SyncPtr(*const c_char);
unsafe impl Sync for SyncPtr {}

static ABI_VERSION: &[u8] = concat!(env!("DOVECOT_ABI_VERSION"), "\0").as_bytes();
static PLUGIN_DEP_FTS: &[u8] = b"fts\0";

#[no_mangle]
pub static fts_xapian_rs_plugin_version: SyncPtr =
    SyncPtr(ABI_VERSION.as_ptr() as *const c_char);

#[no_mangle]
pub static fts_xapian_rs_plugin_dependencies: [SyncPtr; 2] = [
    SyncPtr(PLUGIN_DEP_FTS.as_ptr() as *const c_char),
    SyncPtr(ptr::null()),
];

#[no_mangle]
pub unsafe extern "C" fn fts_xapian_rs_plugin_init(module: *mut c_void) {
    rs_shim_plugin_init(module)
}

#[no_mangle]
pub extern "C" fn fts_xapian_rs_plugin_deinit() {
    unsafe { rs_shim_plugin_deinit() }
}

#[repr(C)]
pub struct RsConfig {
    pub partial: u32,
    pub substring_max_terms: u32,
    pub substring_budget_ms: u32,
    pub substring_max_matches: u32,
    pub max_hits: u32,
    pub index_unknown_headers: bool,
    pub verbose: u32,
    pub index_threads: u32,
}

#[repr(C)]
pub struct RsArg {
    pub kind: c_int,
    pub header: *const c_char,
    pub value: *const c_char,
    pub negated: bool,
}

#[repr(C)]
pub struct RsLookupOut {
    pub claimed: *mut u8,
    pub claimed_len: usize,
    pub definite: *mut u32,
    pub definite_len: usize,
    pub maybe: *mut u32,
    pub maybe_len: usize,
}

fn cstr_to_string(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(p) }.to_str().ok().map(|s| s.to_string())
    }
}

fn set_error(error_out: *mut *mut c_char, msg: &str) {
    if error_out.is_null() {
        return;
    }
    let c = CString::new(msg).unwrap_or_else(|_| CString::new("error").unwrap());
    unsafe { *error_out = c.into_raw() };
}

fn clear_out(out: &mut RsLookupOut) {
    out.claimed = ptr::null_mut();
    out.claimed_len = 0;
    out.definite = ptr::null_mut();
    out.definite_len = 0;
    out.maybe = ptr::null_mut();
    out.maybe_len = 0;
}

fn leak_u32s(v: Vec<u32>) -> (*mut u32, usize) {
    if v.is_empty() {
        return (ptr::null_mut(), 0);
    }
    let boxed = v.into_boxed_slice();
    let len = boxed.len();
    (Box::into_raw(boxed) as *mut u32, len)
}

unsafe fn free_u32s(p: *mut u32, len: usize) {
    if !p.is_null() && len > 0 {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(p, len)));
    }
}

unsafe fn free_bytes(p: *mut u8, len: usize) {
    if !p.is_null() && len > 0 {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(p, len)));
    }
}

fn fill_out(out: &mut RsLookupOut, outcome: &LookupOutcome, n_args: usize) {
    clear_out(out);
    let mut claimed = vec![0u8; n_args];
    for &idx in &outcome.claimed {
        if idx < n_args {
            claimed[idx] = 1;
        }
    }
    let claimed = claimed.into_boxed_slice();
    out.claimed_len = claimed.len();
    if !claimed.is_empty() {
        out.claimed = Box::into_raw(claimed) as *mut u8;
    }
    let (dp, dl) = leak_u32s(outcome.definite.clone());
    out.definite = dp;
    out.definite_len = dl;
    let (mp, ml) = leak_u32s(outcome.maybe.clone());
    out.maybe = mp;
    out.maybe_len = ml;
}

#[no_mangle]
pub unsafe extern "C" fn rs_backend_new(
    cfg: *const RsConfig,
    index_root: *const c_char,
    error_out: *mut *mut c_char,
) -> *mut c_void {
    let r = catch_unwind(AssertUnwindSafe(|| -> Result<*mut c_void, String> {
        if cfg.is_null() || index_root.is_null() {
            return Err("null argument".into());
        }
        let c = &*cfg;
        let root = CStr::from_ptr(index_root)
            .to_str()
            .map_err(|_| "non-utf8 index root".to_string())?;
        let search_cfg = SearchConfig {
            partial: c.partial as usize,
            substring_max_terms: c.substring_max_terms as usize,
            substring_budget_ms: c.substring_budget_ms as u64,
            substring_max_matches: c.substring_max_matches as usize,
            max_hits: c.max_hits,
            index_unknown_headers: c.index_unknown_headers,
            session_max_bytes: DEFAULT_SESSION_MAX_BYTES,
            index_threads: c.index_threads as usize,
        };
        let b = Backend::open(search_cfg, c.verbose, Path::new(root))?;
        Ok(Box::into_raw(Box::new(b)) as *mut c_void)
    }));
    match r {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            set_error(error_out, &e);
            ptr::null_mut()
        }
        Err(_) => {
            log(2, "fts-xapian-rs: panic in FFI entry point");
            set_error(error_out, "panic in fts-xapian-rs");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn rs_backend_free(rs: *mut c_void) {
    guard((), || {
        if !rs.is_null() {
            drop(Box::from_raw(rs as *mut Backend));
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn rs_get_last_uid(
    rs: *mut c_void,
    guid: *const c_char,
    uidvalidity: u32,
) -> i64 {
    guard(-1, || {
        if rs.is_null() {
            return -1;
        }
        let b = &*(rs as *mut Backend);
        let Some(guid) = cstr_to_string(guid) else {
            return -1;
        };
        match b.last_uid(&guid, uidvalidity) {
            Ok(v) => v as i64,
            Err(e) => {
                log(2, &format!("fts-xapian-rs: state error: {e}"));
                -1
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_lookup(
    rs: *mut c_void,
    guid: *const c_char,
    uidvalidity: u32,
    args: *const RsArg,
    n_args: usize,
    and_args: bool,
    out: *mut RsLookupOut,
) -> c_int {
    guard(-1, || -> c_int {
        if rs.is_null() || out.is_null() {
            return -1;
        }
        clear_out(&mut *out);
        let Some(guid) = cstr_to_string(guid) else {
            return -1;
        };
        let mut search_args: Vec<SearchArg> = Vec::with_capacity(n_args);
        for i in 0..n_args {
            let a = &*args.add(i);
            let kind = match a.kind {
                0 => ArgKind::Text,
                1 => ArgKind::Body,
                2 => ArgKind::Header,
                _ => ArgKind::Other,
            };
            search_args.push(SearchArg {
                kind,
                header: cstr_to_string(a.header),
                value: cstr_to_string(a.value).unwrap_or_default(),
                negated: a.negated,
            });
        }
        let b = &mut *(rs as *mut Backend);
        match b.lookup(&guid, uidvalidity, &search_args, and_args) {
            Ok(outcome) => {
                fill_out(&mut *out, &outcome, n_args);
                0
            }
            Err(e) => {
                log(2, &format!("fts-xapian-rs: lookup failed: {e}"));
                -1
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_lookup_multi(
    rs: *mut c_void,
    guids: *const *const c_char,
    uidvalidities: *const u32,
    n_boxes: usize,
    args: *const RsArg,
    n_args: usize,
    and_args: bool,
    outs: *mut RsLookupOut,
) -> c_int {
    guard(-1, || -> c_int {
        if rs.is_null() || outs.is_null() || (n_boxes > 0 && (guids.is_null() || uidvalidities.is_null())) {
            return -1;
        }
        for i in 0..n_boxes {
            clear_out(&mut *outs.add(i));
        }
        let mut boxes: Vec<(String, u32)> = Vec::with_capacity(n_boxes);
        for i in 0..n_boxes {
            let g = *guids.add(i);
            let Some(guid) = cstr_to_string(g) else {
                return -1;
            };
            boxes.push((guid, *uidvalidities.add(i)));
        }
        let mut search_args: Vec<SearchArg> = Vec::with_capacity(n_args);
        for i in 0..n_args {
            let a = &*args.add(i);
            let kind = match a.kind {
                0 => ArgKind::Text,
                1 => ArgKind::Body,
                2 => ArgKind::Header,
                _ => ArgKind::Other,
            };
            search_args.push(SearchArg {
                kind,
                header: cstr_to_string(a.header),
                value: cstr_to_string(a.value).unwrap_or_default(),
                negated: a.negated,
            });
        }
        let b = &mut *(rs as *mut Backend);
        match b.lookup_multi(&boxes, &search_args, and_args) {
            Ok(outcomes) => {
                for (i, outcome) in outcomes.iter().enumerate() {
                    fill_out(&mut *outs.add(i), outcome, n_args);
                }
                0
            }
            Err(e) => {
                log(2, &format!("fts-xapian-rs: lookup_multi failed: {e}"));
                -1
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_lookup_out_free(out: *mut RsLookupOut) {
    guard((), || {
        if out.is_null() {
            return;
        }
        let o = &mut *out;
        free_bytes(o.claimed, o.claimed_len);
        free_u32s(o.definite, o.definite_len);
        free_u32s(o.maybe, o.maybe_len);
        clear_out(o);
    });
}

#[no_mangle]
pub unsafe extern "C" fn rs_rescan(
    rs: *mut c_void,
    visible_guids: *const *const c_char,
    n_visible: usize,
) -> c_int {
    guard(-1, || {
        if rs.is_null() || (n_visible > 0 && visible_guids.is_null()) {
            return -1;
        }
        let mut visible: Vec<String> = Vec::with_capacity(n_visible);
        for i in 0..n_visible {
            if let Some(g) = cstr_to_string(*visible_guids.add(i)) {
                visible.push(g);
            }
        }
        let b = &mut *(rs as *mut Backend);
        match b.rescan(&visible) {
            Ok(()) => 0,
            Err(e) => {
                log(2, &format!("fts-xapian-rs: rescan failed: {e}"));
                -1
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_optimize(rs: *mut c_void) -> c_int {
    guard(-1, || -> c_int {
        if rs.is_null() {
            return -1;
        }
        let b = &mut *(rs as *mut Backend);
        match b.optimize() {
            Ok(()) => 0,
            Err(e) => {
                log(2, &format!("fts-xapian-rs: optimize failed: {e}"));
                -1
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_update_new(rs: *mut c_void) -> *mut c_void {
    guard(ptr::null_mut(), || {
        if rs.is_null() {
            return ptr::null_mut();
        }
        Box::into_raw(Box::new(UpdateCtx::new(rs as *mut Backend))) as *mut c_void
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_update_set_mailbox(
    ctx: *mut c_void,
    guid: *const c_char,
    uidvalidity: u32,
    unset: bool,
) {
    guard((), || {
        if ctx.is_null() {
            return;
        }
        let c = &mut *(ctx as *mut UpdateCtx);
        let g = cstr_to_string(guid);
        c.set_mailbox(g.as_deref(), uidvalidity, unset);
    });
}

#[no_mangle]
pub unsafe extern "C" fn rs_update_expunge(ctx: *mut c_void, uid: u32) {
    guard((), || {
        if ctx.is_null() {
            return;
        }
        let c = &mut *(ctx as *mut UpdateCtx);
        c.expunge(uid);
    });
}

#[no_mangle]
pub unsafe extern "C" fn rs_update_set_build_key(
    ctx: *mut c_void,
    uid: u32,
    kind: c_int,
    hdr_name: *const c_char,
    content_type: *const c_char,
    disposition: *const c_char,
) -> bool {
    guard(false, || {
        if ctx.is_null() {
            return false;
        }
        let c = &mut *(ctx as *mut UpdateCtx);
        let hdr = cstr_to_string(hdr_name);
        let ctype = cstr_to_string(content_type);
        let disp = cstr_to_string(disposition);
        c.set_build_key(uid, kind, hdr.as_deref(), ctype.as_deref(), disp.as_deref())
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_update_build_more(
    ctx: *mut c_void,
    data: *const u8,
    size: usize,
) -> c_int {
    guard(-1, || -> c_int {
        if ctx.is_null() || data.is_null() || size == 0 {
            return 0;
        }
        let c = &mut *(ctx as *mut UpdateCtx);
        let bytes = slice::from_raw_parts(data, size);
        c.build_more(bytes);
        0
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_update_deinit(ctx: *mut c_void) -> c_int {
    guard(-1, || -> c_int {
        if ctx.is_null() {
            return 0;
        }
        let c = Box::from_raw(ctx as *mut UpdateCtx);
        if c.deinit() {
            0
        } else {
            -1
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn rs_free_string(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_roundtrip_is_empty_by_default() {
        let mut out = RsLookupOut {
            claimed: ptr::null_mut(),
            claimed_len: 0,
            definite: ptr::null_mut(),
            definite_len: 0,
            maybe: ptr::null_mut(),
            maybe_len: 0,
        };
        unsafe { rs_lookup_out_free(&mut out) };
        assert!(out.claimed.is_null());
    }
}
