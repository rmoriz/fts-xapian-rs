#!/usr/bin/env bash
# Build the release plugin for the architecture of the running Debian system
# and package it as a .deb plus raw .so artifacts under dist/.
#
# usage (inside Debian trixie / the dev image):
#   VERSION=0.1.0 packaging/build-deb.sh
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
VERSION="${VERSION:-0.1.0}"
ARCH=$(dpkg --print-architecture)
CONFIG="${DOVECOT_CONFIG:-/usr/lib/dovecot/dovecot-config}"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target}"

# Distro tag (e.g. debian13, ubuntu2604): plugin ABI is bound to the Dovecot
# headers of the distro, so version and artifact names carry it. Read only
# ID/VERSION_ID in subshells: sourcing os-release would overwrite VERSION.
OS_ID=$(. /etc/os-release; printf '%s' "$ID")
OS_VERSION_ID=$(. /etc/os-release; printf '%s' "$VERSION_ID")
DISTRO="${OS_ID}${OS_VERSION_ID//./}"
PKG_VERSION="${VERSION}+${DISTRO}"

[ -f "$CONFIG" ] || { echo "dovecot-config not found at $CONFIG" >&2; exit 1; }
MODDIR=$(sed -n 's/^dovecot_moduledir=//p' "$CONFIG")
[ -n "$MODDIR" ] || { echo "dovecot_moduledir missing in $CONFIG" >&2; exit 1; }
INC=$(sed -n 's/^LIBDOVECOT_INCLUDE=//p' "$CONFIG" | tr -d "'" | awk '{print $1}' | sed 's/^-I//')
INC="${INC:-/usr/include/dovecot}"

cd "$REPO"

echo "== build release plugin (distro: $DISTRO, arch: $ARCH)"
cargo build --release -p fts-xapian-rs
PLUGIN="$TARGET_DIR/release/libfts_xapian_rs.so"
[ -f "$PLUGIN" ] || { echo "missing $PLUGIN" >&2; exit 1; }

echo "== build settings module"
SETTINGS_SO=$(mktemp)
trap 'rm -f "$SETTINGS_SO"' EXIT
cc -shared -fPIC -O2 -DHAVE_CONFIG_H -DFTS_XAPIAN_RS_SETTINGS_ONLY \
    -I"$INC" -I"$REPO/crates/dovecot-shim/include" \
    "$REPO/crates/dovecot-shim/src/shim.c" -o "$SETTINGS_SO"

mkdir -p "$REPO/dist"
install -m 0755 "$PLUGIN" "$REPO/dist/lib21_fts_xapian_rs_plugin_${DISTRO}_${ARCH}.so"
install -m 0755 "$SETTINGS_SO" "$REPO/dist/lib21_fts_xapian_rs_settings_${DISTRO}_${ARCH}.so"

echo "== stage package"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE" "$SETTINGS_SO"' EXIT
mkdir -p "$STAGE/DEBIAN" "$STAGE$MODDIR/settings" "$STAGE/usr/share/doc/fts-xapian-rs"
install -m 0755 "$PLUGIN" "$STAGE$MODDIR/lib21_fts_xapian_rs_plugin.so"
install -m 0755 "$SETTINGS_SO" "$STAGE$MODDIR/settings/lib21_fts_xapian_rs_settings.so"
install -m 0644 "$REPO/README.md" "$STAGE/usr/share/doc/fts-xapian-rs/README.md"
install -m 0644 "$REPO/COPYING" "$STAGE/usr/share/doc/fts-xapian-rs/COPYING"
install -m 0644 "$REPO/AUTHORS" "$STAGE/usr/share/doc/fts-xapian-rs/AUTHORS"
cat > "$STAGE/usr/share/doc/fts-xapian-rs/copyright" <<'COPYRIGHT'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: fts-xapian-rs
Upstream-Contact: rmoriz <https://github.com/rmoriz>
Source: https://github.com/rmoriz/fts-xapian-rs
License: LGPL-2.1
 This project is a Rust reimplementation of fts-xapian
 (https://github.com/grosjo/fts-xapian, Copyright (c) 2019 Joan Moreau).
 Vendored xapian-rusty keeps its MIT license.
COPYRIGHT

INSTALLED_SIZE=$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)
cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: fts-xapian-rs
Version: $PKG_VERSION
Architecture: $ARCH
Maintainer: fts-xapian-rs maintainers <noreply@localhost>
Installed-Size: $INSTALLED_SIZE
Depends: dovecot-core (>= 2.4~), libxapian30, libc6, libstdc++6, libgcc-s1
Section: mail
Priority: optional
Description: Xapian full-text search backend for Dovecot 2.4 (Rust)
 fts-xapian-rs provides the fts_xapian_rs Dovecot full-text search backend.
 It keeps the index in Xapian (one glass database per mailbox), stores durable
 state (watermark, uidvalidity, expunge queue) in SQLite, and matches
 Dovecot's own search semantics.
CONTROL

OUT="$REPO/dist/fts-xapian-rs_${PKG_VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT" >/dev/null
echo "== built:"
ls -l "$REPO/dist" | sed 's/^/   /'
