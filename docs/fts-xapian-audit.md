# Audit: dovecot-fts-xapian 1.9.3

**State:** reviewed source `external/fts-xapian` (commit `a2e8cdd`).
**Method:** full source-code analysis, no build, no runtime test.
There are **no tests and no CI** (`run-test.sh.in` is a Valgrind wrapper from
the Dovecot tree, not a test suite). Findings are therefore derived from the
code; "certain" means directly provable from the code, "likely" means it
depends on runtime conditions.

**Scope:** 2,330 lines of C++/C in 6 files, an `#include`d `.cpp` (unity
build), a hand-built thread pool, two SQLite databases plus one Xapian
database **per mailbox**.

---

## A. Critical: memory safety, deadlock, corruption

### A1. The mutex is "handed over" via a heap pointer — exclusion is not guaranteed
`fts-backend-xapian-functions.cpp:177-219`, used at `:393-405`, `:897-932`,
`:950-957`, `:1018-1045`, `:1179-1186`, `:1196-1198`.

```cpp
lck = new std::unique_lock<std::timed_mutex>(backend->mutex, std::defer_lock);
while(!(lck->try_lock_for(...))) { ... }
backend->mutex_t = lck;            // (1)
...
delete(backend->mutex_t);          // (2)
```

`backend->mutex_t` is **one** pointer for **all** threads. Two threads calling
`get_lock()` at the same time overwrite it: one `unique_lock` object is
orphaned, its destructor never runs, and **the mutex stays locked forever**.
Conversely, `release_lock()` in thread B can delete thread A's lock object and
thus release the mutex while A is still in the critical section — exclusion is
gone. Exactly these sections contain `replace_document()`,
`backend->dbw->close(); delete(backend->dbw)` and clearing `docs`. Result:
data race on `dbw`, double `delete`, at best a crashed Dovecot process, at
worst index corruption. Additionally, `get_lock`/`release_lock` are not RAII —
any early `return` in between leaves the mutex locked.

**Certain.** This is the most severe finding.

### A2. Busy loop when the Xapian DB is locked (100% CPU, hung process)
`:944` (loop condition) + `:1013-1052` (else branch, no `sleep`) +
`:807-828` (`checkDB()` returns `false` on `DatabaseLockError` without setting
`err`).

If the DB is locked by another process (a second indexer, a running
`doveadm fts optimize`, LMTP autoindex in parallel with `doveadm index`), the
document stays in status 3, `checkDB()` fails, and the thread retries without
pausing. Since `while ((!err) && ((!toclose) || (doc != NULL)))` never ends
while `doc != NULL`, `close()` → `~XDocsWriter()` → `join()` blocks → the
Dovecot process hangs. This is the pattern behind "dovecot indexer hangs / CPU
at 100%".

**Certain** (the code path is unambiguous).

### A3. Stack overflow via `sprintf` into a 1000-byte buffer
`:783` `char title[1000];` / `:794`

```cpp
sprintf(title,"DW #%ld (%s,%s) - ", n, backend->boxname, backend->xap_db);
```

`xap_db` is an absolute path (`<home>/<index-root>/xapian-indexes/db_<guid>`),
`boxname` up to 255 characters. With deep virtual home directories or long
paths the buffer is too small: stack smash in the mail process. In addition
`:788` `char err_s[10000]` with `sprintf` and error texts.

**Certain** (the limit is just not reachable in every setup).

### A4. `strlen()` on data that is not NUL-terminated
`fts-backend-xapian.cpp:451-468`, call at `:460-461`

```cpp
if(strlen(d) < (unsigned long)fts_xapian_settings.partial) return 0;
```

The Dovecot API explicitly says: *"it doesn't need to be NUL-terminated. size
contains the data size in bytes"* (`fts-api.h:131-135`). `strlen()` reads past
the end of the buffer (OOB read, immediately visible under ASAN). A second
bug in the same block: chunks shorter than `partial` are **discarded**, even
though they may be part of a word — words spanning a chunk boundary are
indexed wrongly or not at all.

**Certain.**

### A5. `p_free()` on a stack variable
`:683-693` (`lookup_multi` error path)

```cpp
void* p=&box_results;      // struct array on the stack
p_free(result->pool, p);
```

`p_free()` expects a pool pointer. The stack gets added to the pool's free
list → pool corruption on the next allocation. The right function would be
`p_array_free()`.

**Certain.**

### A6. `i_array_init()` on caller-owned arrays
`:618-624`, `:647`

The arrays `result->definite_uids`, `maybe_uids`, `scores` belong to the
caller and are already initialised from its pool (`fts-search.c:44-52`). An
`i_array_init()` on them resets them to the system pool: the old pool memory
is lost (leak per lookup), and the new seq ranges live outside the pool that
is freed at the end of the search. Long-running IMAP processes therefore leak
per search.

**Certain.**

### A7. Unchecked return values = crash
- `:1420-1422` `FILE *f = fopen(version_file,"w+"); fprintf(f,...)` → `fprintf(NULL)` on ENOSPC/EACCES.
- `:1410` `std::filesystem::directory_iterator(backend->path)` without `error_code` → exception across the C boundary → `std::terminate`.
- `:485-494` `opendir()` unchecked, then `readdir(dirp)` → NULL deref.

**Certain.**

### A8. Query leak per search
`:579`, `:585`

```cpp
q2 = new Xapian::Query(global_op, *q, *(qs[i]->get_query(db)));
```

The `Query*` returned by `get_query()` is dereferenced and never deleted — a
leak per term per search.

**Certain.**

---

## B. Search semantics: false hits and vanished hits

Common cause: `fts-backend-xapian-functions.cpp:1614` sets
`a->match_always = true` for **every** arg of type TEXT/BODY/HEADER — even
when the translation produced nothing meaningful. Dovecot then does **not**
re-filter these args (`fts-api.h:152-158`). Every bug in the translation thus
becomes a wrong search result.

### B1. Args with subargs are recursed into instead of ignored (AND group under OR)
`:1504-1527`, `:1614`.

Dovecot calls the backend **per boolean level** (`fts-search.c:205-228`) and
requires args with subargs to be ignored (`fts-api.h:155-157`). fts-xapian
still recurses into `SEARCH_OR`/`SEARCH_SUB` (`:1518`), builds `SUB` groups
internally as `OP_OR` (`:1516`), and then sets `match_always = true` on the
**group arg** (`:1614`).

Effect: for `OR (SUB …)` — an AND group below an OR level — the group is
marked as "matched" based on an OR query; the results of the responsible
sub-level are overwritten by that → **false positives**. For `AND (OR …)` the
recursion happens to be semantically correct, but costs double work. No bug
in the much more common form without nested groups.

**Certain** (mechanism); frequency of the bug: low, since nested
`OR (SUB …)` searches are rare.

### B2. Every search becomes a substring search, truncated at 100 words
`:1528-1605`: the search term is **always** expanded through the dictionary,
`searchDict1` = `SELECT keyword FROM dict WHERE keyword like '%…%'`
(`fts-backend-xapian.h:28-30`), result limited to `LIMIT 100`.

- "foo" also finds "buffoon" and "foobar" → **false positives**.
- If more than 100 words contain the substring, the rest are silently
  discarded → **false negatives**. For short/Latin fragments (`ing`, `ung`,
  `ver`) this is the normal case.

**Certain.** This is the price of the "partial" hack; the correct approach
would be: exact words as terms, wildcards through the dictionary.

### B3. Search terms shorter than `partial=3` return "nothing found"
`:413` `if(t->length() < limit) return;` (limit = `partial`) + `:1614`
match_always.

`SEARCH SUBJECT Öl`, `SEARCH FROM Jo`, every number < 100 … → no condition in
the query, `get_query()` returns `MatchNothing` (`:569`), arg counts as
answered → **mail is not found**. The README lists `partial=3` as minimum
length, but the consequence (silent false negatives instead of falling back
to Dovecot's own scanner) is a bug, not a feature.

**Certain.**

### B4. Uncommitted documents are invisible, `last_uid` is stale
`fts-backend-xapian.cpp:236-247` (`update_deinit` writes nothing),
`:444-449` (`refresh` = `return 0`), `:895-931` (commit only at > 5000 docs
or memory pressure), `:1152-1262` (flush only when the mailbox is closed).

Xapian only writes on `commit`/`close`. Therefore: after LMTP delivery, the
mail is not searchable for seconds to hours depending on process lifetime, and
`get_last_uid` (`:186-224`, `get_value_upper_bound`) returns a value that is
too low → Dovecot re-indexes the same mails. Ignoring `refresh` even though
Dovecot calls it before every lookup is a missed interface.

**Certain.** Explains both "search does not find new mail" and re-index churn.

### B5. A failed search is reported as "no hits"
`:621-625`: if the DB cannot be opened, `definite_uids` is initialised empty
and `0` (success) is returned. Dovecot 2.4 no longer has an `fts_enforced`
fallback — a visible error would be better than a silently empty result.

**Certain.**

### B6. `open_readonly` creates a database
`:1084-1094`: `Xapian::Database(path, DB_CREATE_OR_OPEN)`. A search on a
mailbox that was never indexed **creates** an empty DB directory; on read-only
filesystems it fails (→ B5). Correct would be `DB_OPEN` without create.

**Certain.**

### B7. `get_last_uid` = "highest UID ever indexed", not "everything below is indexed"
`:186-224` plus error paths that silently discard docs (`:984-989`,
`:1006-1011`, `:767-770` `doc_create` returns `false` after an error,
`:1049-1051`), plus the term cap `XAPIAN_MAXTERMS_PERDOC` (`:725`).

Every gap below the highest UID counts as indexed → a mail is permanently
unfindable until someone runs `doveadm fts rescan`. A backend must advance the
watermark **monotonically and without gaps**.

**Likely** (depends on how often errors occur; the mechanism is certain).

### B8. No UIDVALIDITY in the key
`:1361-1400`: the index name is `db_<mailbox-guid>`. The GUID survives some
restores/migrations (dsync) while UIDVALIDITY starts over and UIDs are reused.
Old documents then match new mails → false positives. `get_last_uid` can also
be too high.

**Likely** (setup-dependent, but real after a restore).

---

## C. Operations

### C1. `doveadm fts optimize` works with relative paths
`fts-backend-xapian.cpp:485-527`

```cpp
dirp = opendir(backend->path);            // absolute
...
sqlite3_open_v2(dp->d_name, ...);         // FILE NAME ONLY
...
db = new Xapian::WritableDatabase(s.c_str(), ...);  // FILE NAME ONLY
```

Both are resolved relative to the **current working directory**. The
optimizer therefore only works if the process happens to be in the index
directory — otherwise nothing happens or garbage is created in the CWD. In
addition `:515-527`: `while(!ok)` with unlimited retries → hangs on a locked
or broken DB. The README recommends exactly this command as a daily cronjob.

**Certain.** The recommended maintenance path is broken in this way.

### C2. Expunge: one SQLite open/exec/close per deleted mail
`fts-backend-xapian.cpp:258-283`. For 10,000 deleted mails: 10,000
transactions with journal fsync. Errors are only logged (`i_error`), the
expunge is then **lost** → tombstone gone → document stays in the index
forever (search gets slower, disk grows). No busy timeout → `SQLITE_BUSY`
against the optimizer is enough.

**Certain.**

### C3. Global settings overwritten per backend
`fts-backend-xapian.cpp:69`, `:118-126`. `static struct fts_xapian_settings`
is overwritten on every `init()` with the settings of the respective user.
With `doveadm fts optimize -A` (all users in one process) and in any
multi-user process, the last initialised user wins.

**Certain.**

### C4. Errors never reach Dovecot
`update_set_build_key` returns `FALSE` on thread errors (`:370`, `:414`) —
which according to the API means "do not index this key", not "error".
`update_build_more` always returns 0 (`:467`), `update_deinit` always 0
(`:236-247`). Indexing errors only exist in syslog; Dovecot considers the
mails indexed.

**Certain.**

### C5. Memory usage is structural
`:55` `std::vector<XDoc*> docs` holds the **complete mail text** (`strings` in
`XDoc`) per queue entry, backpressure only at 10,000 docs (`:407-424`), plus
the Xapian cache (`lowmemory` default 300 MB) plus `/proc/meminfo` polling
**per document** (`:886`, `:892`). This is the cause of the README
recommendation `vsz_limit = 2G`.

**Certain.**

### C6. Logging
`syslog()` mixed with `i_info()`/`i_error()`; in container/`log_path` setups
the `syslog` lines end up elsewhere. With `verbose>0`, mailbox names and
**search terms** are logged (`:645`, `:1266`) — personal data in the log.

**Certain.**

---

## D. Code quality

- **No tests, no CI, no fuzzing.** Search semantics is exactly the area where
  this code is wrong (B1–B3) — and nobody notices.
- **2,330 lines in 6 files**, of which 1,617 are in an `#include`d
  "functions" file (unity build); classes with manual `new`/`delete`,
  `malloc`/`realloc`/`free` mixed with `i_malloc`/`i_free`.
- **Exception handling consistently `catch (Xapian::Error e)` by value**
  (slicing), and then "carry on" — errors become log lines.
- **2.3/2.4 compatibility via macro ifdefs** (`FTS_DOVECOT24`,
  `FTS_MAIL_USER_INIT_THREE_ARGS`, `DOVECOT_VERSION_*`) in 4 files.
- **Commit history**: mostly "Issue #NNN" without description; 30+ fixes in
  the last 40 commits — high regression rate.
- **Per-mailbox architecture**: own Xapian DB + `_dict.db` + `_exp.db` per
  mailbox. With 50,000 mailboxes that is 150,000 files/SQLite DBs; every
  `doveadm index -A` opens/closes them one by one.
- **Version update deletes all indexes** (`:1404-1423`): every plugin update
  is a full reindex of all mailboxes.

---

## E. What a Rust rebuild must do differently

The audit is also the requirements list. The bugs above are not "C++
accidents" but **design bugs** that a Rust port would inherit just as well if
it copied the structure:

1. **State ≠ index.** `last_indexed_uid`, `uidvalidity`, pending tombstones
   belong in a separate, durable, transactional store (SQLite, one DB per
   user, WAL mode) — not in the search engine and not in process memory.
2. **One commit boundary per update session.** The backend call with which
   Dovecot signals "done" must have made the data durable (WAL ack with
   Quickwit, `commit()` with Tantivy). Before that, `last_uid` must not
   advance; afterwards, the mail must be searchable (or explicitly documented
   as "not yet visible").
3. **No thread pool in the mail process.** One writer, one queue, RAII locks
   (`std::sync::Mutex`/`parking_lot`), no spin loops, no heap-allocated lock
   guards.
4. **Query translation as a pure, testable function.** `mail_search_arg` →
   query tree, with unit tests for SUB/OR/NOT/wildcards/short tokens and an
   explicit "I can't do this" → `match_always = false` instead of guessing.
5. **Errors are errors.** `Result` up to the FFI boundary, `-1` to Dovecot,
   no silent empty results.
6. **UIDVALIDITY in the key**, GUID only for mailbox identity.
7. **Tombstones batched**, idempotent and without loss on errors; re-indexing
   a UID must invalidate its tombstone.
8. **Differential tests** against `doveadm search` on a real Maildir corpus —
   the test fts-xapian never had.

## F. Effort vs. benefit

- **Patch upstream** (if staying with Xapian): A2 (busy loop), C1 (relative
  paths), A4 (`strlen`), B4 (commit in `update_deinit`), A7 (`fopen` check),
  A1 (RAII lock). About 6 small patches that noticeably improve reality — but
  the semantics bugs B1–B3 and the per-mailbox architecture remain.
- **Rebuild in Rust**: justified. The core logic (query translation, state,
  batching) is smaller and testable in Rust; the FFI layer remains the only
  `unsafe` part.
- **With Quickwit as backend**: the requirements from E. are achievable with
  Quickwit (ingest ack = WAL, batches, delete tasks), but the visibility gap
  (commit interval) becomes part of the product and has to be decided
  deliberately.
