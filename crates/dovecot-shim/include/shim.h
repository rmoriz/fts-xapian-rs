#ifndef FTS_XAPIAN_RS_SHIM_H
#define FTS_XAPIAN_RS_SHIM_H

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

struct rs_config {
    unsigned int partial;
    unsigned int substring_max_terms;
    unsigned int substring_budget_ms;
    unsigned int substring_max_matches;
    unsigned int max_hits;
    bool index_unknown_headers;
    unsigned int verbose;
    unsigned int index_threads;
};

enum rs_arg_kind { RS_ARG_TEXT = 0, RS_ARG_BODY = 1, RS_ARG_HEADER = 2, RS_ARG_OTHER = 3 };

struct rs_arg {
    int kind;
    const char *header;
    const char *value;
    bool negated;
};

struct rs_lookup_out {
    unsigned char *claimed;
    size_t claimed_len;
    unsigned int *definite;
    size_t definite_len;
    unsigned int *maybe;
    size_t maybe_len;
};

/* Rust -> C shim entry points (called by the exported plugin symbols). */
void rs_shim_plugin_init(void *module);
void rs_shim_plugin_deinit(void);

/* C shim -> Rust logging bridge. level: 0 info, 1 warning, 2 error. */
void rs_log(int level, const char *msg);

/* Rust-exported functions called from the shim (defined in
   crates/fts-xapian-rs). */
void *rs_backend_new(const struct rs_config *cfg, const char *index_root,
                     char **error_out);
void rs_backend_free(void *rs);
long long rs_get_last_uid(void *rs, const char *guid, unsigned int uidvalidity);
int rs_lookup(void *rs, const char *guid, unsigned int uidvalidity,
              const struct rs_arg *args, size_t n_args, bool and_args,
              struct rs_lookup_out *out);
void rs_lookup_out_free(struct rs_lookup_out *out);
int rs_lookup_multi(void *rs, const char *const *guids,
                    const unsigned int *uidvalidities, size_t n_boxes,
                    const struct rs_arg *args, size_t n_args, bool and_args,
                    struct rs_lookup_out *outs);
int rs_rescan(void *rs, const char *const *visible_guids, size_t n_visible);
int rs_optimize(void *rs);
void *rs_update_new(void *rs);
void rs_update_set_mailbox(void *ctx, const char *guid, unsigned int uidvalidity,
                           bool unset);
void rs_update_expunge(void *ctx, unsigned int uid);
bool rs_update_set_build_key(void *ctx, unsigned int uid, int kind,
                             const char *hdr_name, const char *content_type,
                             const char *disposition);
int rs_update_build_more(void *ctx, const unsigned char *data, size_t size);
int rs_update_deinit(void *ctx);
void rs_free_string(char *s);

#ifdef __cplusplus
}
#endif

#endif
