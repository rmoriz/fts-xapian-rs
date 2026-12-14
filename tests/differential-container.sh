#!/usr/bin/env bash
# Runs INSIDE the dev image: compares UID results of fts-xapian-rs against
# Dovecot's plain (non-FTS) search over the same corpus for tests/queries.txt.
set -euo pipefail
cd /work

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
MODDIR=$(sed -n 's/^dovecot_moduledir=//p' /usr/lib/dovecot/dovecot-config)
COUNT="${DIFF_COUNT:-2000}"

echo "== build plugin + settings"
cargo build -p fts-xapian-rs >/dev/null
mkdir -p "$MODDIR/settings"
cc -shared -fPIC -O2 -DHAVE_CONFIG_H -DFTS_XAPIAN_RS_SETTINGS_ONLY \
    -I/usr/include/dovecot -I/work/crates/dovecot-shim/include \
    /work/crates/dovecot-shim/src/shim.c \
    -o "$MODDIR/settings/lib21_fts_xapian_rs_settings.so"
cp "$TARGET_DIR/debug/libfts_xapian_rs.so" "$MODDIR/lib21_fts_xapian_rs_plugin.so"

id vmail >/dev/null 2>&1 || useradd -r -m -d /var/vmail -s /usr/sbin/nologin vmail
rm -rf /var/vmail/test
mkdir -p /var/vmail/test/Maildir
bash /work/tests/corpus.sh /var/vmail/test/Maildir "$COUNT" >/dev/null
chown -R vmail:vmail /var/vmail/test

write_conf() {
    local mode="$1"
    local plugins ftsblock
    if [ "$mode" = "fts" ]; then
        plugins="fts fts_xapian_rs"
        ftsblock="fts_driver = xapian_rs
fts_autoindex = yes
fts xapian_rs {
  verbose = 0
}"
    else
        plugins=""
        ftsblock=""
    fi
    cat > /etc/dovecot/dovecot.conf <<CONF
dovecot_config_version = 2.4.0
dovecot_storage_version = 2.4.0
protocols = imap
listen = 127.0.0.1
ssl = no
auth_allow_cleartext = yes
auth_mechanisms = plain
mail_driver = maildir
mail_home = /var/vmail/%{user}
mail_path = %{home}/Maildir
mail_plugins = $plugins
log_path = /tmp/dovecot-diff.log
passdb static {
  password = {PLAIN}test
}
userdb static {
  fields {
    uid = vmail
    gid = vmail
    home = /var/vmail/%{user}
  }
}
language en {
  default = yes
}
$ftsblock
service auth {
  unix_listener auth-userdb {
  }
}
CONF
}

stop_dovecot() {
    dovecot -c /etc/dovecot/dovecot.conf stop >/dev/null 2>&1 || true
    sleep 0.5
}

run_queries() {
    local out="$1"
    : > "$out"
    local mailboxes="INBOX Sent Archive Work Spam"
    while IFS= read -r q; do
        [ -z "$q" ] && continue
        for mb in $mailboxes; do
            local res
            # shellcheck disable=SC2086
            res=$(eval "doveadm search -u test mailbox $mb $q" 2>/dev/null | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
            printf '%s\t%s\t%s\n' "$mb" "$q" "$res" >> "$out"
        done
    done < /work/tests/queries.txt
}

echo "== run with FTS ($COUNT mails)"
rm -f /tmp/dovecot-diff.log
write_conf fts
dovecot -c /etc/dovecot/dovecot.conf
doveadm index -u test '*' >/dev/null
run_queries /tmp/res-fts.txt
stop_dovecot
cat /tmp/dovecot-diff.log | grep -E "Error|Fatal" | head -10 || true

echo "== run without FTS (plain scan)"
write_conf nofts
dovecot -c /etc/dovecot/dovecot.conf
run_queries /tmp/res-nofts.txt
stop_dovecot

echo "== compare"
if diff -u /tmp/res-nofts.txt /tmp/res-fts.txt > /tmp/res.diff; then
    echo "DIFFERENTIAL OK ($(wc -l < /tmp/res-fts.txt) query results identical)"
else
    echo "DIFFERENTIAL MISMATCH"
    head -60 /tmp/res.diff
    exit 1
fi

echo "== known divergence: accent folding (documented, FTS is a superset)"
# "creme" matches "Crème" with FTS accent folding; Dovecot's plain scan is accent-sensitive.
write_conf fts
dovecot -c /etc/dovecot/dovecot.conf
OUT=$(doveadm search -u test mailbox INBOX subject creme | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
stop_dovecot
[ -n "$OUT" ] || { echo "FAIL: accent-folded query returned nothing"; exit 1; }
echo "accent-folded subject creme -> $OUT"

stop_dovecot

