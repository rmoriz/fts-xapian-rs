#!/usr/bin/env bash
# Benchmark harness, runs INSIDE the dev image.
# Measures bulk index, search latency, peak RSS, index size and delivery cost
# for fts-xapian 1.9.3 (baseline) and fts-xapian-rs on the same corpus.
set -euo pipefail
cd /work

COUNT="${BENCH_COUNT:-10000}"
DELIVER="${BENCH_DELIVER:-200}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
MODDIR=$(sed -n 's/^dovecot_moduledir=//p' /usr/lib/dovecot/dovecot-config)
ROOT=/var/vmail/test/Maildir
STATE_DB="$ROOT/xapian-rs/state.db"

echo "== build plugins" >&2
# fts-xapian baseline from a clean copy of the reference sources
rm -rf /tmp/ftsx
mkdir -p /tmp/ftsx
git -C /work/external/fts-xapian archive HEAD | tar -x -C /tmp/ftsx
(
    cd /tmp/ftsx
    autoreconf -vi >/tmp/ftsx-autoreconf.log 2>&1
    ./configure --with-dovecot=/usr/lib/dovecot >/tmp/ftsx-configure.log 2>&1
    make -j4 >/tmp/ftsx-make.log 2>&1
) || { echo "fts-xapian build failed" >&2; tail -20 /tmp/ftsx-make.log >&2; exit 1; }
mkdir -p "$MODDIR/settings"
cp /tmp/ftsx/src/.libs/lib21_fts_xapian_plugin.so "$MODDIR/lib21_fts_xapian_plugin.so"
cp /tmp/ftsx/src/.libs/lib21_fts_xapian_settings.so.0.0.0 "$MODDIR/settings/lib21_fts_xapian_settings.so"

# fts-xapian-rs (release build)
cargo build --release -p fts-xapian-rs >/dev/null
cc -shared -fPIC -O2 -DHAVE_CONFIG_H -DFTS_XAPIAN_RS_SETTINGS_ONLY \
    -I/usr/include/dovecot -I/work/crates/dovecot-shim/include \
    /work/crates/dovecot-shim/src/shim.c \
    -o "$MODDIR/settings/lib21_fts_xapian_rs_settings.so"
cp "$TARGET_DIR/release/libfts_xapian_rs.so" "$MODDIR/lib21_fts_xapian_rs_plugin.so"

id vmail >/dev/null 2>&1 || useradd -r -m -d /var/vmail -s /usr/sbin/nologin vmail

echo "== generate corpus ($COUNT mails)" >&2
rm -rf /tmp/corpus
mkdir -p /tmp/corpus
bash /work/tests/corpus.sh /tmp/corpus "$COUNT" >/dev/null

write_conf() {
    local backend="$1" plugins driver block
    case "$backend" in
        xapian)
            plugins="fts fts_xapian"
            driver="xapian"
            block="fts xapian {
  verbose = 0
}"
            ;;
        xapian_rs)
            plugins="fts fts_xapian_rs"
            driver="xapian_rs"
            block="fts xapian_rs {
  verbose = 0
}"
            ;;
    esac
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
fts_driver = $driver
fts_autoindex = yes
log_path = /tmp/dovecot-bench.log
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
$block
service auth {
  unix_listener auth-userdb {
  }
}
CONF
}

QUERIES=(
    'body rechnung'
    'body angebot'
    'body invoice'
    'subject angebot'
    'body "rechnung angebot"'
    'text rechnung'
    'header X-Spam-Flag YES'
    'body factura'
    'body "contrat client"'
    'body zzznotpresentword'
)

percentile() {
    sort -n "$1" | awk -v p="$2" '{a[NR]=$1} END { if (NR==0) {print 0; exit} idx=int((NR-1)*p/100)+1; if (idx<1) idx=1; if (idx>NR) idx=NR; print a[idx] }'
}

bench_backend() {
    local backend="$1"
    local name="$2"
    stop_dovecot
    echo "== bench $backend" >&2
    rm -rf "$ROOT"
    mkdir -p "$ROOT"
    cp -a /tmp/corpus/. "$ROOT"/
    chown -R vmail:vmail /var/vmail/test
    write_conf "$backend"
    rm -f /tmp/dovecot-bench.log
    dovecot -c /etc/dovecot/dovecot.conf
    sleep 0.5

    # sampler for peak RSS of all dovecot processes
    local rss_file=/tmp/rss-$backend.txt
    echo 0 > "$rss_file"
    (
        while true; do
            cur=$(ps -eo rss,args --no-headers 2>/dev/null | awk '/dovecot|indexer-worker|\bimap\b/ && !/awk/ {s+=$1} END {print s+0}')
            [ "$cur" -gt "$(cat "$rss_file" 2>/dev/null || echo 0)" ] && echo "$cur" > "$rss_file"
            sleep 0.05
        done
    ) &
    local sampler=$!

    # bulk index
    local t0=$(date +%s%N)
    doveadm index -u test '*' >/dev/null
    local t1=$(date +%s%N)
    local index_ms=$(( (t1 - t0) / 1000000 ))
    sleep 1
    local peak_rss_kb=$(cat "$rss_file")

    # search latency (microseconds per doveadm search call, 5 reps per query)
    local lat_file=/tmp/lat-$backend.txt
    : > "$lat_file"
    local q r ts te
    for q in "${QUERIES[@]}"; do
        for r in 1 2 3 4 5; do
            ts=$(date +%s%N)
            eval "doveadm search -u test mailbox INBOX $q" >/dev/null 2>&1 || true
            te=$(date +%s%N)
            printf '%s\t%s\n' "$q" "$(( (te - ts) / 1000 ))" >> "$lat_file"
        done
    done

    # index size on disk
    local idx_dir idx_bytes
    if [ "$backend" = xapian ]; then idx_dir="$ROOT/xapian-indexes"; else idx_dir="$ROOT/xapian-rs"; fi
    idx_bytes=$(du -sb "$idx_dir" | awk '{print $1}')

    # delivery cost: save DELIVER mails into INBOX
    local files=()
    mapfile -t files < <(find /var/vmail/test/Maildir/cur -type f | head -n "$DELIVER")
    t0=$(date +%s%N)
    for f in "${files[@]}"; do
        doveadm save -u test -m INBOX < "$f" >/dev/null 2>&1 || true
    done
    t1=$(date +%s%N)
    local deliver_ms=$(( (t1 - t0) / 1000000 ))

    kill "$sampler" 2>/dev/null || true
    wait "$sampler" 2>/dev/null || true
    stop_dovecot

    cut -f2 "$lat_file" > "$lat_file.us"
    local p50=$(percentile "$lat_file.us" 50)
    local p95=$(percentile "$lat_file.us" 95)
    local p99=$(percentile "$lat_file.us" 99)
    : > "/tmp/perq-$backend.txt"
    for q in "${QUERIES[@]}"; do
        grep -F "$q"$'\t' "$lat_file" | cut -f2 > /tmp/one-query.txt
        printf '%s\t%s\n' "$q" "$(percentile /tmp/one-query.txt 50)" >> "/tmp/perq-$backend.txt"
    done
    # write metrics to a file, one key=value per line
    local mf="/tmp/metrics-$backend.txt"
    {
        echo "name=$name"
        echo "index_ms=$index_ms"
        echo "peak_rss_kb=$peak_rss_kb"
        echo "idx_bytes=$idx_bytes"
        echo "deliver_ms=$deliver_ms"
        echo "deliver_n=${#files[@]}"
        echo "p50_us=$p50"
        echo "p95_us=$p95"
        echo "p99_us=$p99"
    } > "$mf"
}

stop_dovecot() {
    dovecot -c /etc/dovecot/dovecot.conf stop >/dev/null 2>&1 || true
    sleep 0.5
}
trap stop_dovecot EXIT

bench_backend xapian "fts-xapian 1.9.3"
bench_backend xapian_rs "fts-xapian-rs"

metric() { sed -n "s/^$2=//p" "/tmp/metrics-$1.txt"; }

echo
echo "| Metrik | $(metric xapian name) | $(metric xapian_rs name) |"
echo "|---|---|---|"
echo "| Bulk-Index ($COUNT Mails, 5 Mailboxen) | $(metric xapian index_ms) ms | $(metric xapian_rs index_ms) ms |"
echo "| Suche p50 (doveadm search) | $(metric xapian p50_us) µs | $(metric xapian_rs p50_us) µs |"
echo "| Suche p95 | $(metric xapian p95_us) µs | $(metric xapian_rs p95_us) µs |"
echo "| Suche p99 | $(metric xapian p99_us) µs | $(metric xapian_rs p99_us) µs |"
echo "| Peak RSS (alle Dovecot-Prozesse) | $(( $(metric xapian peak_rss_kb) / 1024 )) MB | $(( $(metric xapian_rs peak_rss_kb) / 1024 )) MB |"
echo "| Indexgröße | $(( $(metric xapian idx_bytes) / 1024 / 1024 )) MB | $(( $(metric xapian_rs idx_bytes) / 1024 / 1024 )) MB |"
echo "| Zustellung ($(metric xapian deliver_n) Mails, doveadm save) | $(metric xapian deliver_ms) ms | $(metric xapian_rs deliver_ms) ms |"
echo
echo "| Query (Median, µs) | $(metric xapian name) | $(metric xapian_rs name) |"
echo "|---|---|---|"
while IFS=$'\t' read -r q v; do
    ov=$(grep -F "$q"$'\t' /tmp/perq-xapian.txt | cut -f2)
    echo "| \`$q\` | $ov | $v |"
done < /tmp/perq-xapian_rs.txt
