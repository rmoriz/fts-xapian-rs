# fts-xapian-rs

A Dovecot full-text-search backend (`fts_xapian_rs`) built on Xapian, with the
plugin logic written in Rust. It replaces the C++ [fts-xapian] plugin with an
implementation that has durable state (SQLite), a clear commit boundary, search
semantics that match Dovecot's own search, and tests. For **Dovecot 2.4**.

Background: [audit of fts-xapian 1.9.3](docs/fts-xapian-audit.md).

## Architecture (short version)

```
Dovecot 2.4  ──C ABI──▶  dovecot-shim (C, ABI translation, no state)
                              │
                              ▼
                         fts-core (Rust: query planner, update session, SQLite state)
                              │
                              ▼
                         xapian-index (vendored xapian-rusty + additions)
                              │
                              ▼
                         Xapian (one glass database per mailbox)
```

- Index: `<Dovecot index root>/xapian-rs/db_<mailbox_guid>`; state in
  `xapian-rs/state.db` (SQLite, WAL): watermark, `uidvalidity`, covered UID
  ranges, expunge queue.
- Visibility: `commit()` in `update_deinit()`; only afterwards is the watermark
  advanced.
- No thread pool in mail processes: one writer per mailbox and process (a second
  handle waits up to 1 s, then errors); across processes Xapian's file lock with
  5 × 200 ms retry, then an error to Dovecot (logged).
- Warnings are logged for the 8 MB per-document text cap, `max_hits` fallback
  and panics at the FFI boundary (panics are caught and logged, never unwound
  into C).
- Search: arguments are processed one boolean level at a time (OR/SUB/INTHREAD
  are ignored). Approximations are returned as `maybe_uids` for Dovecot to
  verify — never silently claimed as exact.

## Requirements

- Dovecot **2.4** with `dovecot-dev` headers (tested with 2.4.1)
- Xapian ≥ 1.4 headers/library (`libxapian-dev`), a C compiler
- Rust (stable) + Cargo to build

## Build and installation

```sh
cargo build --release -p fts-xapian-rs
packaging/install.sh            # installs plugin + settings module, prints a config snippet
```

`packaging/install.sh` reads `dovecot_moduledir` and `LIBDOVECOT_INCLUDE` from
`/usr/lib/dovecot/dovecot-config` (override with `DOVECOT_CONFIG=`).

### Example configuration and timer (`contrib/`)

- `contrib/dovecot/90-fts-xapian-rs.conf` — drop-in for Debian's
  `/etc/dovecot/conf.d/`: enables `fts` + `fts_xapian_rs`, sets
  `fts_driver = xapian_rs`, adds the mandatory `language` block and the
  `fts xapian_rs { }` settings block.
- `contrib/systemd/fts-xapian-rs-optimize.service` + `.timer` — runs
  `doveadm fts optimize -A` daily to drain the expunge queue and keep the
  index compact.
- `contrib/README.md` — installation steps for both.

### Binaries and Debian packages

`packaging/build-deb.sh` (run on Debian trixie, Ubuntu 26.04 or in the
respective Docker image under `docker/`, with `VERSION=…`; default `0.1.0`)
builds the release plugin against the Dovecot headers of the running system
and writes to `dist/`. The plugin ABI is bound to the Dovecot version, so the
distro is part of the version and artifact names:

- `fts-xapian-rs_<version>+<distro>_<arch>.deb` (e.g.
  `…+debian13_amd64.deb`, `…+ubuntu2604_arm64.deb`; installs the plugin and
  settings module into `/usr/lib/dovecot/modules`, depends on
  `dovecot-core (>= 2.4~)`, `libxapian30`)
- `lib21_fts_xapian_rs_plugin_<distro>_<arch>.so` and
  `lib21_fts_xapian_rs_settings_<distro>_<arch>.so` (raw binaries)

Supported build targets:

| Distro image | Dovecot | Plugin ABI |
|---|---|---|
| Debian 13 (`docker/Dockerfile`) | 2.4.1 | `2.4.ABIv1`-era headers |
| Ubuntu 26.04 (`docker/Dockerfile.ubuntu2604`) | 2.4.2 | `2.4.ABIv2` |

Install the package built for your distro; a Debian package will not load in
Ubuntu's Dovecot (and vice versa) because of the different plugin ABI.

GitHub Actions (`.github/workflows/ci.yml`) runs on pushes, pull requests and
`v*` tags; a newer push to the same ref cancels older runs (`concurrency`):

- `test` — `cargo test --workspace` and `clippy -D warnings` on Ubuntu
- `e2e` — Docker E2E and differential test on Debian 13 (Dovecot 2.4.1) and
  Ubuntu 26.04 (Dovecot 2.4.2)
- `package` — matrix Debian 13 / Ubuntu 26.04 × `amd64`, `arm64` (via
  QEMU/buildx): builds the plugin and `.deb` artifacts for all combinations
- `rolling` — on pushes to `main`, publishes the `.deb` files and `.so` binaries
  for all distro/architecture combinations to the rolling release
  (https://github.com/rmoriz/fts-xapian-rs/releases/tag/rolling), replacing the
  previous assets
- `release` — on `v*` tags, attaches all `.deb` files and `.so` binaries to a
  GitHub Release

## Configuration (Dovecot 2.4)

```
mail_plugins = fts fts_xapian_rs
fts_driver = xapian_rs
fts_autoindex = yes

language en {
  default = yes
}

fts xapian_rs {
  partial = 3
  substring_max_terms = 10000000
  substring_budget_ms = 5000
  substring_max_matches = 10000
  max_hits = 100000
  index_unknown_headers = no
  verbose = 0
}
```

| Setting | Default | Meaning |
|---|---|---|
| `partial` | 3 | (Reserved; token length is bounded by the scan budget) |
| `substring_max_terms` | 10000000 | Maximum number of terms scanned per lookup; beyond that, fall back to Dovecot's scan (a 1.3M-term INBOX scans in ~0.3 s) |
| `substring_budget_ms` | 5000 | Time budget for the term snapshot across tokens/prefixes |
| `substring_max_matches` | 10000 | Maximum matching terms collected per token; beyond that, fall back to Dovecot's scan (prevents huge OR queries for very short/common substrings) |
| `max_hits` | 100000 | Maximum UIDs per lookup; beyond that, fall back |
| `index_unknown_headers` | no | Also index unknown headers under their own `h<hash>` field (fast `SEARCH HEADER X-…`). Their names/values are always in the combined `X` field for `SEARCH TEXT`; off saves only the duplicate per-header field, such `SEARCH HEADER` queries then fall back to the scan |
| `index_threads` | 0 | Worker threads for parallel document building during a batch flush: 0 = auto (`available_parallelism`, fallback 1), 1 = sequential, N = at most N. Batches with fewer than 8 documents stay sequential; the Xapian writer/commit remains single-threaded per mailbox |
| `verbose` | 0 | 0 = quiet, > 0 = one info line at backend start |

### The mandatory `language` block

Dovecot 2.4's core FTS plugin refuses to initialise any backend unless the
configuration contains at least one `language <code> { ... }` block with
`default = yes` (otherwise backend init fails with `languages settings:
Invalid settings: No language { .. } defined`). The block is required by the
core FTS plugin, not by fts-xapian-rs, and **this backend ignores it**:

- `fts_xapian_rs` does no stemming and has no stop-word lists. Text is folded
  (lower-cased, accents removed except Japanese dakuten) and tokenised by
  Xapian's `TermGenerator` without a stemmer, so the language code does not
  change indexing or querying.
- Exactly one language block may set `default = yes`; additional blocks (other
  languages) are allowed and ignored as well.
- The block only matters if you later switch the driver to a backend that
  uses language-specific analysis (for example fts-flatcurve or Solr), where
  the same configuration is picked up for stemming and stop words.

## Operations

- Initial indexing: `doveadm index -A` (or automatically via `fts_autoindex`).
- New mail is searchable after `update_deinit()` (one commit per update session).
- Document preparation (tokenizing/building Xapian documents) runs in parallel
  worker threads when a session flushes a batch of at least 8 documents;
  writes and commit stay serialized through one writer per mailbox, and
  in-flight document builds are bounded (at most `2 * index_threads`
  documents and 32 MB of input text).
- **Session budget 128 MB:** an update context buffers finished documents until
  the commit. Once the buffer reaches 128 MB (e.g. long-lived direct-indexing
  contexts), the session commits early and clears the buffer; memory stays
  bounded and the watermark stays correct.
- **Expunges are queued** (table `expunge`) and only applied to the Xapian
  databases as `delete_document` by `doveadm fts optimize -A`. `optimize` peeks
  at the tombstones, deletes and commits in Xapian, and removes the queue rows
  only afterwards — an error or crash never loses a tombstone. Until then the
  tombstone documents stay in the index; they are harmless because Dovecot
  resolves UIDs and drops messages that no longer exist, but the index would
  otherwise keep growing. Run `optimize` after deletions or from a timer.
- `doveadm fts rescan -A` deletes index databases and state rows only for
  mailboxes visible in the calling user's namespace (foreign indexes of shared
  mailboxes are left alone); re-index afterwards.
- If a mailbox's database is corrupt or missing while its state says it is
  indexed, the update path resets the state and fails that batch (logged) so
  the next index/search starts again from UID 0; a lookup on a missing or
  corrupt database reports an error (Dovecot falls back to scanning unindexed
  mail), never an empty result. The per-mailbox watermark is the highest
  covered UID (real mailboxes may start above UID 1 and have expunge gaps).

## Search semantics

Dovecot's own (non-FTS) search is a case-insensitive **substring** search. This
backend returns the same UID sets for the same queries (see the differential
test) with these rules:

- **One token** (`BODY invoice`): term-snapshot substring over the words of the
  field → exact candidate set → `definite_uids` (fast, no verification).
- **Multiple tokens** (`BODY "invoice vibecoding party"`): the AND of the single sets is
  a superset of the real substring hits → `maybe_uids`; Dovecot verifies the
  candidates itself and produces exact results. The cost is that candidate
  mail has to be read (see measurements below).
- **`SEARCH TEXT`** is answered from the index: the combined field `X` holds
  all header names and values (including MIME part headers and unknown headers)
  and the body field `B`; a single token is a `definite_uids` lookup over
  `X`+`B`, multiple tokens use candidate verification like `BODY`.
- **Special characters** (`foo-bar`, `a@b.c`), leading/trailing whitespace,
  **`*`** (Dovecot treats it literally, not as a wildcard), or exceeding the
  budget: the argument is not claimed, Dovecot scans itself.
- Text of distinct headers/body parts is indexed separated by spaces (no
  artificial words across part boundaries); `message/*` parts are indexed; words
  up to 240 bytes (Xapian's term limit) are indexed completely (Xapian's default
  would be 64 bytes).
- **Accent folding** (NFD, combining marks removed except Japanese dakuten):
  `creme` matches `Crème`. Deliberate deviation from Dovecot's accent-sensitive
  scan search (the FTS result is a superset).
- Headers: Subject=`S`, From=`A`, To=`T`, Cc=`C`, Bcc=`D`, Message-Id=`M`,
  List-Id=`L`, combined header text=`X` (used by `SEARCH TEXT`), body=`B`;
  unknown headers additionally under `h<fnv8>` only with
  `index_unknown_headers = yes` (default `no` — `SEARCH HEADER X-…` then falls
  back to the scan). MIME part headers are indexed in `X`.

### Apple Mail / iOS Mail search

Apple Mail on macOS and iOS searches IMAP accounts **server-side** (not via
Spotlight/local index) and sends an IMAP `SEARCH ... TEXT` query. That maps to
Dovecot's `SEARCH_TEXT`, which is not the same as `BODY`:

- `BODY` matches only the decoded body text.
- `TEXT` also matches header **names**, all header values (including unknown
  headers and MIME part headers) and the body.

Optimising only `BODY` was therefore not enough for Apple/iOS Mail. Before the
TEXT support change, `SEARCH_TEXT` was left to Dovecot's own full scan: on the
57k-message `mail100` INBOX `TEXT rechnung` took ~40 s while `BODY rechnung`
was already sub-second, so Apple Mail searches were slow despite the fast
Xapian body index.

The backend now indexes a combined field `X` containing all header names and
values (including MIME part headers and unknown headers) and plans `TEXT` as a
`X`+`B` lookup. A single token is answered from the index; multiple tokens use
the usual candidate verification. This required a one-time state/schema bump
(`DB_VERSION = 4`) and reindex, and makes the index larger than a body-only
index. `index_unknown_headers` still only controls the separate per-header
`h<hash>` field for direct `SEARCH HEADER X-...` queries; header names/values
always contribute to `X`.

## Known limitations

- Dovecot 2.4 only (no 2.3 branch in the shim).
- `refresh` is a no-op (visibility comes from the commit in `update_deinit`).
- Expunges only take effect after `doveadm fts optimize`.
- Multi-token searches are exact, but slightly more expensive than fts-xapian
  (candidate verification).
- Unknown headers are not indexed in their own per-header field by default
  (`index_unknown_headers = no`); they are still in the combined `X` field for
  `SEARCH TEXT`, while `SEARCH HEADER X-…` falls back to the scan.
- Dovecot's FTS pipeline applies its built-in HTML-to-text parser before
  handing `text/html` parts to the backend, so tokens that occur only in HTML
  markup (tag/attribute/script/style names) are not in the index for `BODY` or
  `TEXT`; Dovecot's plain scan still matches them. Body text is indexed
  normally.

## Tests

```sh
cargo test --workspace            # unit and integration tests (no Dovecot needed)
cargo clippy --workspace --all-targets -- -D warnings
./tests/e2e.sh                    # Dovecot 2.4.1 in Docker: index/search/rescan/optimize/corruption
./tests/differential.sh           # FTS vs. Dovecot scan: identical UID sets
./bench/run.sh                    # benchmark against fts-xapian 1.9.3 → bench/results.md
```

The Docker scripts use `docker/Dockerfile` (Debian trixie, Dovecot 2.4.1, Rust,
Xapian, libicu/sqlite for building the fts-xapian baseline).

## Measurements

See [bench/results.md](bench/results.md). Summary (10,000 mails, 5 mailboxes,
Debian trixie, Dovecot 2.4.1):

| Metric | fts-xapian 1.9.3 | fts-xapian-rs |
|---|---|---|
| Bulk index | 23.8 s | **2.5 s** |
| Search p50 | 55.3 ms | **21.7 ms** |
| Search p95 | 90.9 ms | **65.6 ms** |
| Search p99 | 94.7 ms | **83.0 ms** |
| Peak RSS (Dovecot processes) | 29 MB | 29 MB |
| Index size | **9 MB** | 10 MB |
| Delivery (200 mails, `doveadm save`) | **7.7 s** | 10.9 s |

Search latency includes `doveadm` process startup and is dominated by it on
this 10k-mail corpus; numbers vary by roughly ±20 % on a shared host.
fts-xapian-rs is clearly faster for bulk indexing, indexed single-token
queries (`body …`, `subject …`, `text …`) and p95/p99; the slowest remaining
case is multi-token candidate verification (`body "… …"`), while searches on
unknown headers without `index_unknown_headers = yes` use Dovecot's scan. The
index is 10 MB vs. 9 MB because `SEARCH TEXT` now covers all header names and
values (including unknown and MIME part headers) in the combined `X` field;
delivery includes indexing that extra header text. Internal changes in this
version: documents are stored with docid == UID (no document fetch per hit),
terms are indexed without positional data (the planner never uses phrase/NEAR
queries, roughly halving index size), substring term
filtering runs in C++ with the scan budget enforced while iterating, a read
handle is reused per lookup, and document building runs in parallel worker
threads during batch flushes (`index_threads`, default auto; the writer/commit
stays single-threaded). In a micro-benchmark over 60k terms, a substring
lookup dropped from 13.6 ms to 6.7 ms; 2000-hit searches take 0.9 ms. The
128 MB session buffer budget bounds memory in long-lived update contexts; on
this corpus peak RSS is identical to the predecessor (29 MB).

## Project layout

```
crates/fts-core        query planner, state, session, document builder (safe, no FFI)
crates/xapian-index    Xapian bindings (vendored xapian-rusty) + database wrapper
crates/fts-xapian-rs   plugin FFI (cdylib) + backend orchestration
crates/dovecot-shim    C shim for the Dovecot 2.4 ABI (vfuncs, settings, args)
tests/                 E2E, differential test, corpus generator, query list
bench/                 benchmark scripts and results
packaging/install.sh   installation into the Dovecot module path
packaging/build-deb.sh release build + Debian packages (amd64/arm64)
contrib/               example Dovecot drop-in config and systemd optimize timer
.github/workflows/     CI/CD (test, E2E, package matrix, tag releases)
COPYING, AUTHORS       LGPL-2.1 license text, credits (prior work: fts-xapian)
docs/                  audit of the fts-xapian predecessor
```

## License and credits

GNU Lesser General Public License, version 2.1 — see [COPYING](COPYING).
Credits and prior work (notably [fts-xapian] by Joan Moreau, of which this
is a Rust reimplementation) are listed in [AUTHORS](AUTHORS). The vendored
`xapian-rusty` crate keeps its MIT license.

[fts-xapian]: https://github.com/grosjo/fts-xapian
