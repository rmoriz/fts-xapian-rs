/* Dovecot 2.4 C shim for fts-xapian-rs. All logic lives in Rust. */

#include "lib.h"
#include "settings.h"
#include "settings-parser.h"

#include "shim.h"

/* ---------------- Settings ---------------- */

struct fts_xapian_rs_settings {
    pool_t pool;
    unsigned int partial;
    unsigned int substring_max_terms;
    unsigned int substring_budget_ms;
    unsigned int substring_max_matches;
    unsigned int max_hits;
    bool index_unknown_headers;
    unsigned int verbose;
    unsigned int index_threads;
};

#undef DEF
#define DEF(type, name) \
    SETTING_DEFINE_STRUCT_##type("fts_xapian_rs_"#name, name, \
                                 struct fts_xapian_rs_settings)

static const struct setting_define fts_xapian_rs_setting_defines[] = {
    { .type = SET_FILTER_NAME, .key = "fts_xapian_rs" },
    DEF(UINT, partial),
    DEF(UINT, substring_max_terms),
    DEF(UINT, substring_budget_ms),
    DEF(UINT, substring_max_matches),
    DEF(UINT, max_hits),
    DEF(BOOL, index_unknown_headers),
    DEF(UINT, verbose),
    DEF(UINT, index_threads),
    SETTING_DEFINE_LIST_END
};

static const struct fts_xapian_rs_settings fts_xapian_rs_default_settings = {
    .partial = 3,
    .substring_max_terms = 10000000,
    .substring_budget_ms = 5000,
    .substring_max_matches = 10000,
    .max_hits = 100000,
    .index_unknown_headers = FALSE,
    .verbose = 0,
    .index_threads = 0,
};

const struct setting_parser_info fts_xapian_rs_setting_parser_info = {
    .name = "fts_xapian_rs",
    .plugin_dependency = "lib21_fts_xapian_rs_plugin",
    .defines = fts_xapian_rs_setting_defines,
    .defaults = &fts_xapian_rs_default_settings,
    .struct_size = sizeof(struct fts_xapian_rs_settings),
    .pool_offset1 = 1 + offsetof(struct fts_xapian_rs_settings, pool),
};

#ifdef FTS_XAPIAN_RS_SETTINGS_ONLY

const char *fts_xapian_rs_settings_version = DOVECOT_ABI_VERSION;
const struct setting_parser_info *const fts_xapian_rs_settings_set_infos[] = {
    &fts_xapian_rs_setting_parser_info,
    NULL,
};

#else /* full plugin shim */

#include "mail-storage.h"
#include "mail-storage-private.h"
#include "mail-storage-hooks.h"
#include "mail-user.h"
#include "mail-namespace.h"
#include "mailbox-list.h"
#include "mailbox-list-iter.h"
#include "mail-search.h"
#include "fts-api.h"
#include "fts-api-private.h"
#include "fts-user.h"
#include "module-context.h"
#include "array.h"
#include "seq-range-array.h"

void rs_log(int level, const char *msg)
{
    if (level <= 0)
        i_info("%s", msg);
    else if (level == 1)
        i_warning("%s", msg);
    else
        i_error("%s", msg);
}

/* ---------------- Per-user settings context ---------------- */

struct fts_xapian_rs_user {
    union mail_user_module_context module_ctx;
    struct fts_xapian_rs_settings *set;
};

MODULE_CONTEXT_DEFINE_INIT(fts_xapian_rs_user_module, &mail_user_module_register);

static void fts_xapian_rs_mail_user_deinit(struct mail_user *user)
{
    struct fts_xapian_rs_user *fuser =
        MODULE_CONTEXT_REQUIRE(user, fts_xapian_rs_user_module);

    fuser->module_ctx.super.deinit(user);
    if (fuser->set != NULL)
        settings_free(fuser->set);
}

static void fts_xapian_rs_mail_user_created(struct mail_user *user)
{
    struct fts_xapian_rs_user *fuser;
    struct mail_user_vfuncs *v = user->vlast;

    fuser = p_new(user->pool, struct fts_xapian_rs_user, 1);
    fuser->module_ctx.super = *v;
    user->vlast = &fuser->module_ctx.super;
    v->deinit = fts_xapian_rs_mail_user_deinit;
    MODULE_CONTEXT_SET(user, fts_xapian_rs_user_module, fuser);
}

static int
fts_xapian_rs_mail_user_get(struct mail_user *user, struct event *event,
                            struct fts_xapian_rs_user **fuser_r,
                            const char **error_r)
{
    struct fts_xapian_rs_user *fuser =
        MODULE_CONTEXT_REQUIRE(user, fts_xapian_rs_user_module);
    struct fts_xapian_rs_settings *set;

    if (settings_get(event, &fts_xapian_rs_setting_parser_info, 0,
                     &set, error_r) < 0)
        return -1;
    if (fts_mail_user_init(user, event, FALSE, error_r) < 0) {
        settings_free(set);
        return -1;
    }
    if (fuser->set == NULL)
        fuser->set = set;
    else
        settings_free(set);
    *fuser_r = fuser;
    return 0;
}

/* ---------------- Backend ---------------- */

struct fts_xapian_rs_backend {
    struct fts_backend backend;
    void *rs;
};

struct fts_xapian_rs_update_ctx {
    struct fts_backend_update_context ctx;
    void *rs;
};

struct fts_backend fts_backend_xapian_rs;

static bool rs_box_info(struct mailbox *box, const char **guid_r,
                        unsigned int *uidvalidity_r)
{
    struct mailbox_status status;

    if (fts_mailbox_get_guid(box, guid_r) < 0)
        return FALSE;
    if (mailbox_get_status(box, STATUS_UIDVALIDITY, &status) < 0)
        return FALSE;
    *uidvalidity_r = status.uidvalidity;
    return TRUE;
}

static struct fts_backend *fts_xapian_rs_alloc(void)
{
    struct fts_xapian_rs_backend *b =
        i_new(struct fts_xapian_rs_backend, 1);

    b->backend = fts_backend_xapian_rs;
    return &b->backend;
}

static int fts_xapian_rs_init(struct fts_backend *_backend, const char **error_r)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;
    struct fts_xapian_rs_user *fuser;
    struct rs_config cfg;
    char *rs_err = NULL;

    if (fts_xapian_rs_mail_user_get(_backend->ns->user, _backend->event,
                                    &fuser, error_r) < 0)
        return -1;

    i_zero(&cfg);
    cfg.partial = fuser->set->partial;
    cfg.substring_max_terms = fuser->set->substring_max_terms;
    cfg.substring_budget_ms = fuser->set->substring_budget_ms;
    cfg.substring_max_matches = fuser->set->substring_max_matches;
    cfg.max_hits = fuser->set->max_hits;
    cfg.index_unknown_headers = fuser->set->index_unknown_headers;
    cfg.verbose = fuser->set->verbose;
    cfg.index_threads = fuser->set->index_threads;

    const char *index_root = mailbox_list_get_root_forced(
        _backend->ns->list, MAILBOX_LIST_PATH_TYPE_INDEX);
    b->rs = rs_backend_new(&cfg, index_root, &rs_err);
    if (b->rs == NULL) {
        *error_r = rs_err != NULL ? t_strdup(rs_err) : "fts-xapian-rs init failed";
        rs_free_string(rs_err);
        return -1;
    }
    return 0;
}

static void fts_xapian_rs_deinit(struct fts_backend *_backend)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;

    if (b->rs != NULL)
        rs_backend_free(b->rs);
    i_free(b);
}

static int fts_xapian_rs_get_last_uid(struct fts_backend *_backend,
                                      struct mailbox *box, uint32_t *last_uid_r)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;
    const char *guid;
    unsigned int uidvalidity;
    long long wm;

    if (!rs_box_info(box, &guid, &uidvalidity))
        return -1;
    wm = rs_get_last_uid(b->rs, guid, uidvalidity);
    if (wm < 0)
        return -1;
    *last_uid_r = (uint32_t)wm;
    return 0;
}

static int fts_xapian_rs_is_uid_indexed(struct fts_backend *_backend,
                                        struct mailbox *box, uint32_t uid,
                                        uint32_t *last_indexed_uid_r)
{
    uint32_t wm;

    if (fts_xapian_rs_get_last_uid(_backend, box, &wm) < 0)
        return -1;
    *last_indexed_uid_r = wm;
    return (uid <= wm) ? 1 : 0;
}

static struct fts_backend_update_context *
fts_xapian_rs_update_init(struct fts_backend *_backend)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;
    struct fts_xapian_rs_update_ctx *ctx =
        i_new(struct fts_xapian_rs_update_ctx, 1);

    ctx->ctx.backend = _backend;
    ctx->rs = rs_update_new(b->rs);
    return &ctx->ctx;
}

static int
fts_xapian_rs_update_deinit(struct fts_backend_update_context *_ctx)
{
    struct fts_xapian_rs_update_ctx *ctx =
        (struct fts_xapian_rs_update_ctx *)_ctx;
    int ret = rs_update_deinit(ctx->rs);

    i_free(ctx);
    return ret < 0 ? -1 : 0;
}

static void
fts_xapian_rs_update_set_mailbox(struct fts_backend_update_context *_ctx,
                                 struct mailbox *box)
{
    struct fts_xapian_rs_update_ctx *ctx =
        (struct fts_xapian_rs_update_ctx *)_ctx;
    const char *guid;
    unsigned int uidvalidity;

    if (box == NULL) {
        rs_update_set_mailbox(ctx->rs, NULL, 0, TRUE);
        return;
    }
    if (!rs_box_info(box, &guid, &uidvalidity)) {
        i_error("fts-xapian-rs: failed to resolve mailbox guid/uidvalidity");
        rs_update_set_mailbox(ctx->rs, NULL, 0, FALSE);
        return;
    }
    rs_update_set_mailbox(ctx->rs, guid, uidvalidity, FALSE);
}

static void fts_xapian_rs_update_expunge(struct fts_backend_update_context *_ctx,
                                         uint32_t uid)
{
    struct fts_xapian_rs_update_ctx *ctx =
        (struct fts_xapian_rs_update_ctx *)_ctx;

    rs_update_expunge(ctx->rs, uid);
}

static bool
fts_xapian_rs_update_set_build_key(struct fts_backend_update_context *_ctx,
                                   const struct fts_backend_build_key *key)
{
    struct fts_xapian_rs_update_ctx *ctx =
        (struct fts_xapian_rs_update_ctx *)_ctx;
    int kind;

    switch (key->type) {
    case FTS_BACKEND_BUILD_KEY_HDR:
        kind = 0;
        break;
    case FTS_BACKEND_BUILD_KEY_MIME_HDR:
        kind = 1;
        break;
    case FTS_BACKEND_BUILD_KEY_BODY_PART:
        kind = 2;
        break;
    case FTS_BACKEND_BUILD_KEY_BODY_PART_BINARY:
        kind = 3;
        break;
    default:
        return FALSE;
    }
    return rs_update_set_build_key(ctx->rs, key->uid, kind, key->hdr_name,
                                   key->body_content_type,
                                   key->body_content_disposition);
}

static void
fts_xapian_rs_update_unset_build_key(struct fts_backend_update_context *_ctx)
{
    (void)_ctx;
}

static int
fts_xapian_rs_update_build_more(struct fts_backend_update_context *_ctx,
                                const unsigned char *data, size_t size)
{
    struct fts_xapian_rs_update_ctx *ctx =
        (struct fts_xapian_rs_update_ctx *)_ctx;

    return rs_update_build_more(ctx->rs, data, size) < 0 ? -1 : 0;
}

static int fts_xapian_rs_refresh(struct fts_backend *_backend)
{
    (void)_backend;
    return 0;
}

static int fts_xapian_rs_rescan(struct fts_backend *_backend)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;
    struct mailbox_list_iterate_context *iter;
    const struct mailbox_info *info;
    ARRAY_TYPE(const_string) guids;
    const char *const *guid_list;
    unsigned int count;
    int ret = 0;

    t_array_init(&guids, 8);
    iter = mailbox_list_iter_init(_backend->ns->list, "*", 0);
    if (iter == NULL) {
        i_error("fts-xapian-rs: rescan: mailbox list iteration failed");
        return -1;
    }
    while ((info = mailbox_list_iter_next(iter)) != NULL) {
        struct mailbox *box;
        const char *guid;

        if ((info->flags & (MAILBOX_NONEXISTENT | MAILBOX_NOSELECT)) != 0)
            continue;
        box = mailbox_alloc(info->ns->list, info->vname, 0);
        if (mailbox_open(box) < 0) {
            i_warning("fts-xapian-rs: rescan: cannot open mailbox %s",
                      info->vname);
            mailbox_free(&box);
            continue;
        }
        if (fts_mailbox_get_guid(box, &guid) == 0)
            array_push_back(&guids, &guid);
        mailbox_free(&box);
    }
    guid_list = array_get(&guids, &count);
    if (rs_rescan(b->rs, guid_list, count) < 0)
        ret = -1;
    if (mailbox_list_iter_deinit(&iter) < 0)
        ret = -1;
    return ret;
}

static int fts_xapian_rs_optimize(struct fts_backend *_backend)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;

    return rs_optimize(b->rs) < 0 ? -1 : 0;
}

static bool
fts_xapian_rs_can_lookup(struct fts_backend *_backend,
                         const struct mail_search_arg *args)
{
    return fts_backend_default_can_lookup(_backend, args);
}

static int
fts_xapian_rs_lookup(struct fts_backend *_backend, struct mailbox *box,
                     struct mail_search_arg *args, enum fts_lookup_flags flags,
                     struct fts_result *result)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;
    const char *guid;
    unsigned int uidvalidity;
    struct rs_arg *rs_args = NULL;
    struct mail_search_arg **orig = NULL;
    struct rs_lookup_out out;
    size_t n = 0, i;

    if (!rs_box_info(box, &guid, &uidvalidity))
        return -1;

    for (struct mail_search_arg *a = args; a != NULL; a = a->next)
        n++;
    if (n > 0) {
        rs_args = i_new(struct rs_arg, n);
        orig = i_new(struct mail_search_arg *, n);
    }
    i = 0;
    for (struct mail_search_arg *a = args; a != NULL; a = a->next, i++) {
        struct rs_arg *ra = &rs_args[i];
        orig[i] = a;
        i_zero(ra);
        if (a->no_fts) {
            ra->kind = RS_ARG_OTHER;
            continue;
        }
        switch (a->type) {
        case SEARCH_TEXT:
            ra->kind = RS_ARG_TEXT;
            break;
        case SEARCH_BODY:
            ra->kind = RS_ARG_BODY;
            break;
        case SEARCH_HEADER:
        case SEARCH_HEADER_ADDRESS:
        case SEARCH_HEADER_COMPRESS_LWSP:
            ra->kind = RS_ARG_HEADER;
            ra->header = a->hdr_field_name;
            break;
        default:
            ra->kind = RS_ARG_OTHER;
            break;
        }
        ra->value = a->value.str;
        ra->negated = a->match_not;
    }

    i_zero(&out);
    int ret = rs_lookup(b->rs, guid, uidvalidity, rs_args, n,
                        (flags & FTS_LOOKUP_FLAG_AND_ARGS) != 0, &out);
    if (ret == 0) {
        for (i = 0; i < n && i < out.claimed_len; i++) {
            if (out.claimed[i])
                orig[i]->match_always = TRUE;
        }
        for (i = 0; i < out.definite_len; i++)
            seq_range_array_add(&result->definite_uids, out.definite[i]);
        for (i = 0; i < out.maybe_len; i++)
            seq_range_array_add(&result->maybe_uids, out.maybe[i]);
    }
    rs_lookup_out_free(&out);
    i_free(rs_args);
    i_free(orig);
    return ret < 0 ? -1 : 0;
}

static int
fts_xapian_rs_lookup_multi(struct fts_backend *_backend,
                           struct mailbox *const boxes[],
                           struct mail_search_arg *args,
                           enum fts_lookup_flags flags,
                           struct fts_multi_result *result)
{
    struct fts_xapian_rs_backend *b =
        (struct fts_xapian_rs_backend *)_backend;
    size_t n_boxes = 0, n_args = 0, i, k;
    const char **guids;
    unsigned int *uidvalidities;
    struct rs_arg *rs_args = NULL;
    struct mail_search_arg **orig = NULL;
    struct rs_lookup_out *outs;
    bool ok = TRUE;
    int ret = -1;

    while (boxes[n_boxes] != NULL)
        n_boxes++;
    for (struct mail_search_arg *a = args; a != NULL; a = a->next)
        n_args++;

    guids = i_new(const char *, n_boxes);
    uidvalidities = i_new(unsigned int, n_boxes);
    outs = i_new(struct rs_lookup_out, n_boxes);

    for (i = 0; i < n_boxes; i++) {
        if (!rs_box_info(boxes[i], &guids[i], &uidvalidities[i])) {
            ok = FALSE;
            break;
        }
    }
    if (ok && n_args > 0) {
        rs_args = i_new(struct rs_arg, n_args);
        orig = i_new(struct mail_search_arg *, n_args);
        i = 0;
        for (struct mail_search_arg *a = args; a != NULL; a = a->next, i++) {
            struct rs_arg *ra = &rs_args[i];
            orig[i] = a;
            i_zero(ra);
            if (a->no_fts) {
                ra->kind = RS_ARG_OTHER;
                continue;
            }
            switch (a->type) {
            case SEARCH_TEXT:
                ra->kind = RS_ARG_TEXT;
                break;
            case SEARCH_BODY:
                ra->kind = RS_ARG_BODY;
                break;
            case SEARCH_HEADER:
            case SEARCH_HEADER_ADDRESS:
            case SEARCH_HEADER_COMPRESS_LWSP:
                ra->kind = RS_ARG_HEADER;
                ra->header = a->hdr_field_name;
                break;
            default:
                ra->kind = RS_ARG_OTHER;
                break;
            }
            ra->value = a->value.str;
            ra->negated = a->match_not;
        }
    }
    if (ok) {
        ret = rs_lookup_multi(b->rs, guids, uidvalidities, n_boxes,
                              rs_args, n_args,
                              (flags & FTS_LOOKUP_FLAG_AND_ARGS) != 0, outs);
    }
    if (ret == 0) {
        struct fts_result *box_results =
            p_new(result->pool, struct fts_result, n_boxes + 1);
        for (i = 0; i < n_boxes; i++) {
            struct fts_result *br = &box_results[i];
            struct rs_lookup_out *o = &outs[i];
            br->box = boxes[i];
            p_array_init(&br->definite_uids, result->pool, 32);
            p_array_init(&br->maybe_uids, result->pool, 32);
            p_array_init(&br->scores, result->pool, 32);
            for (k = 0; k < o->definite_len; k++)
                seq_range_array_add(&br->definite_uids, o->definite[k]);
            for (k = 0; k < o->maybe_len; k++)
                seq_range_array_add(&br->maybe_uids, o->maybe[k]);
        }
        box_results[n_boxes].box = NULL;
        result->box_results = box_results;
        for (i = 0; i < n_args; i++) {
            for (k = 0; k < n_boxes; k++) {
                if (i < outs[k].claimed_len && outs[k].claimed[i]) {
                    orig[i]->match_always = TRUE;
                    break;
                }
            }
        }
    }
    for (i = 0; i < n_boxes; i++)
        rs_lookup_out_free(&outs[i]);
    i_free(outs);
    i_free(guids);
    i_free(uidvalidities);
    i_free(rs_args);
    i_free(orig);
    return ret < 0 ? -1 : 0;
}

struct fts_backend fts_backend_xapian_rs = {
    .name = "xapian_rs",
    .flags = FTS_BACKEND_FLAG_BUILD_FULL_WORDS,
    .v = {
        .alloc = fts_xapian_rs_alloc,
        .init = fts_xapian_rs_init,
        .deinit = fts_xapian_rs_deinit,
        .get_last_uid = fts_xapian_rs_get_last_uid,
        .is_uid_indexed = fts_xapian_rs_is_uid_indexed,
        .update_init = fts_xapian_rs_update_init,
        .update_deinit = fts_xapian_rs_update_deinit,
        .update_set_mailbox = fts_xapian_rs_update_set_mailbox,
        .update_expunge = fts_xapian_rs_update_expunge,
        .update_set_build_key = fts_xapian_rs_update_set_build_key,
        .update_unset_build_key = fts_xapian_rs_update_unset_build_key,
        .update_build_more = fts_xapian_rs_update_build_more,
        .refresh = fts_xapian_rs_refresh,
        .rescan = fts_xapian_rs_rescan,
        .optimize = fts_xapian_rs_optimize,
        .can_lookup = fts_xapian_rs_can_lookup,
        .lookup = fts_xapian_rs_lookup,
        .lookup_multi = fts_xapian_rs_lookup_multi,
    },
};

/* ---------------- Plugin registration ---------------- */

static struct mail_storage_hooks fts_xapian_rs_mail_storage_hooks = {
    .mail_user_created = fts_xapian_rs_mail_user_created,
};

void rs_shim_plugin_init(void *module)
{
    fts_backend_register(&fts_backend_xapian_rs);
    mail_storage_hooks_add(module, &fts_xapian_rs_mail_storage_hooks);
}

void rs_shim_plugin_deinit(void)
{
    fts_backend_unregister(fts_backend_xapian_rs.name);
    mail_storage_hooks_remove(&fts_xapian_rs_mail_storage_hooks);
}

#endif /* FTS_XAPIAN_RS_SETTINGS_ONLY */
