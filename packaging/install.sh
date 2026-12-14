#!/usr/bin/env bash
# Install fts-xapian-rs into Dovecot's module directory.
# usage: [DOVECOT_CONFIG=/usr/lib/dovecot/dovecot-config] packaging/install.sh [path/to/libfts_xapian_rs.so]
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
CONFIG="${DOVECOT_CONFIG:-/usr/lib/dovecot/dovecot-config}"
SO="${1:-}"
if [ -z "$SO" ]; then
    if [ -f "$REPO/target/release/libfts_xapian_rs.so" ]; then
        SO="$REPO/target/release/libfts_xapian_rs.so"
    else
        SO="$REPO/target/debug/libfts_xapian_rs.so"
    fi
fi
[ -f "$SO" ] || { echo "plugin not built: run 'cargo build --release -p fts-xapian-rs' first" >&2; exit 1; }
[ -f "$CONFIG" ] || { echo "dovecot-config not found at $CONFIG" >&2; exit 1; }

MODDIR=$(sed -n 's/^dovecot_moduledir=//p' "$CONFIG")
[ -n "$MODDIR" ] || { echo "dovecot_moduledir missing in $CONFIG" >&2; exit 1; }
INC=$(sed -n 's/^LIBDOVECOT_INCLUDE=//p' "$CONFIG" | tr -d "'" | awk '{print $1}' | sed 's/^-I//')
INC="${INC:-/usr/include/dovecot}"

mkdir -p "$MODDIR/settings"
install -m 0755 "$SO" "$MODDIR/lib21_fts_xapian_rs_plugin.so"
cc -shared -fPIC -O2 -DHAVE_CONFIG_H -DFTS_XAPIAN_RS_SETTINGS_ONLY \
    -I"$INC" -I"$REPO/crates/dovecot-shim/include" \
    "$REPO/crates/dovecot-shim/src/shim.c" \
    -o "$MODDIR/settings/lib21_fts_xapian_rs_settings.so"

cat <<SNIP
Installed:
  $MODDIR/lib21_fts_xapian_rs_plugin.so
  $MODDIR/settings/lib21_fts_xapian_rs_settings.so

dovecot.conf (Dovecot 2.4):
  mail_plugins = fts fts_xapian_rs
  fts_driver = xapian_rs
  language en {
    default = yes
  }
  fts xapian_rs {
    verbose = 0
  }

Initial index:  doveadm index -A
Maintenance:    doveadm fts optimize -A
SNIP
