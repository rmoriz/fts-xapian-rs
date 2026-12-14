#!/usr/bin/env bash
# Runs INSIDE the dev image (Debian trixie + Dovecot 2.4 + Rust).
set -euo pipefail
cd /work

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
MODDIR=$(sed -n 's/^dovecot_moduledir=//p' /usr/lib/dovecot/dovecot-config)

echo "== build plugin"
cargo build -p fts-xapian-rs
PLUGIN="$TARGET_DIR/debug/libfts_xapian_rs.so"
test -f "$PLUGIN"

echo "== install via packaging/install.sh"
bash /work/packaging/install.sh "$PLUGIN" >/dev/null
test -f "$MODDIR/lib21_fts_xapian_rs_plugin.so"
test -f "$MODDIR/settings/lib21_fts_xapian_rs_settings.so"

echo "== prepare user and maildir"
id vmail >/dev/null 2>&1 || useradd -r -m -d /var/vmail -s /usr/sbin/nologin vmail
rm -rf /var/vmail/test
mkdir -p /var/vmail/test/Maildir/{cur,new,tmp}
cat > /var/vmail/test/Maildir/cur/1.test:2,S <<'MAIL'
From: Chef <chef@example.com>
To: test@example.com
Subject: Rechnung 2026
Message-ID: <1@example.com>
Date: Mon, 14 Dec 2026 10:00:00 +0000

Bitte die Rechnung pruefen. Anbei die Details zur Zahlung.
MAIL
cat > /var/vmail/test/Maildir/cur/2.test:2,S <<'MAIL'
From: Kollege <kollege@example.com>
To: test@example.com
Subject: Angebot
Message-ID: <2@example.com>
Date: Mon, 14 Dec 2026 11:00:00 +0000

Hier ist das Angebot fuer naechste Woche.
MAIL
chown -R vmail:vmail /var/vmail/test

echo "== write dovecot config"
cat > /etc/dovecot/dovecot.conf <<'CONF'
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
mail_plugins = fts fts_xapian_rs
fts_driver = xapian_rs
fts_autoindex = yes
log_path = /var/log/dovecot-e2e.log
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
fts xapian_rs {
  verbose = 2
}
language en {
  default = yes
}
service auth {
  unix_listener auth-userdb {
  }
}
CONF
rm -f /var/log/dovecot-e2e.log
dovecot -c /etc/dovecot/dovecot.conf

cleanup() {
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "--- dovecot log ---"
        cat /var/log/dovecot-e2e.log 2>/dev/null || true
        echo "--- end log ---"
    fi
    dovecot -c /etc/dovecot/dovecot.conf stop >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "== rescan + index"
doveadm fts rescan -u test
doveadm index -u test INBOX

echo "== search body rechnung"
OUT1=$(doveadm search -u test mailbox INBOX body rechnung)
echo "$OUT1"
U1=$(echo "$OUT1" | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
[ "$U1" = "1 " ] || { echo "FAIL: expected uid 1, got '$U1'"; cat /var/log/dovecot-e2e.log; exit 1; }

echo "== search body angebot"
OUT2=$(doveadm search -u test mailbox INBOX body angebot)
echo "$OUT2"
U2=$(echo "$OUT2" | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
[ "$U2" = "2 " ] || { echo "FAIL: expected uid 2, got '$U2'"; cat /var/log/dovecot-e2e.log; exit 1; }

echo "== search miss"
OUT3=$(doveadm search -u test mailbox INBOX body keinwort)
[ -z "$OUT3" ] || { echo "FAIL: expected no hits, got '$OUT3'"; cat /var/log/dovecot-e2e.log; exit 1; }

STATE_DB=/var/vmail/test/Maildir/xapian-rs/state.db
DBDIR=/var/vmail/test/Maildir/xapian-rs
echo "== expunge + optimize"
doveadm expunge -u test mailbox INBOX uid 2
doveadm index -u test INBOX
QUEUED=$(sqlite3 "$STATE_DB" "SELECT count(*) FROM expunge;")
echo "queued expunges: $QUEUED"
[ "$QUEUED" = "1" ] || { echo "FAIL: expected 1 queued expunge, got $QUEUED"; exit 1; }
doveadm fts optimize -u test
QUEUED=$(sqlite3 "$STATE_DB" "SELECT count(*) FROM expunge;")
[ "$QUEUED" = "0" ] || { echo "FAIL: expected expunge queue drained, got $QUEUED"; exit 1; }
OUT4=$(doveadm search -u test mailbox INBOX body rechnung)
echo "$OUT4"
U4=$(echo "$OUT4" | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
[ "$U4" = "1 " ] || { echo "FAIL: expected uid 1 after expunge, got '$U4'"; exit 1; }

echo "== rescan drops the index"
doveadm fts rescan -u test
[ -z "$(ls -d "$DBDIR"/db_* 2>/dev/null)" ] || { echo "FAIL: index dirs survived rescan"; exit 1; }
ROWS=$(sqlite3 "$STATE_DB" "SELECT count(*) FROM mailbox;")
[ "$ROWS" = "0" ] || { echo "FAIL: mailbox rows survived rescan: $ROWS"; exit 1; }
# Without an index Dovecot falls back to scanning the mailbox: the hit must stay correct.
OUT5=$(doveadm search -u test mailbox INBOX body rechnung)
U5=$(echo "$OUT5" | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
[ "$U5" = "1 " ] || { echo "FAIL: expected uid 1 via scan after rescan, got '$U5'"; exit 1; }
doveadm index -u test INBOX
[ -d "$DBDIR/db_"* ] 2>/dev/null || ls -d "$DBDIR"/db_* >/dev/null || { echo "FAIL: reindex did not recreate db"; exit 1; }
OUT6=$(doveadm search -u test mailbox INBOX body rechnung)
U6=$(echo "$OUT6" | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
[ "$U6" = "1 " ] || { echo "FAIL: expected uid 1 after rescan+reindex, got '$U6'"; exit 1; }

echo "== corrupt db: lookup fails loudly, update path rebuilds"
for f in "$DBDIR"/db_*/*; do [ -f "$f" ] && echo garbage > "$f"; done
doveadm search -u test mailbox INBOX body rechnung >/tmp/corrupt.out 2>&1 || true
grep -q "lookup failed: index corrupt" /tmp/corrupt.out || { echo "FAIL: corrupt lookup did not report an error"; cat /tmp/corrupt.out; exit 1; }
# Dovecot falls back to scanning unindexed mail, so the result must still be correct.
UC=$(grep -E "^[0-9a-f]{32} [0-9]+$" /tmp/corrupt.out | awk '{print $2}' | tr '\n' ' ')
[ "$UC" = "1 " ] || { echo "FAIL: expected uid 1 via scan fallback, got '$UC'"; exit 1; }
doveadm index -u test INBOX
OUT7=$(doveadm search -u test mailbox INBOX body rechnung)
U7=$(echo "$OUT7" | awk 'NF>=2 {print $2}' | sort -n | tr '\n' ' ')
[ "$U7" = "1 " ] || { echo "FAIL: expected uid 1 after rebuild, got '$U7'"; exit 1; }

echo "E2E OK"
