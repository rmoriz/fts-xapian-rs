/* Host-side stub used when Dovecot headers are not available (cargo test on
   a non-Dovecot machine). The plugin symbols are still exported by Rust but
   do nothing useful without Dovecot. */

#include <stddef.h>
#include <stdbool.h>

void rs_shim_plugin_init(void *module)
{
    (void)module;
}

void rs_shim_plugin_deinit(void)
{
}

void rs_log(int level, const char *msg)
{
    (void)level;
    (void)msg;
}
