#!/usr/bin/env bash
# Host-side runner for the benchmark. Writes bench/results.md.
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGE="${E2E_IMAGE:-fts-xapian-rs-dev}"
if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    docker build -t "$IMAGE" docker/
fi
docker volume create fts-xapian-rs-target >/dev/null

OUT=$(docker run --rm \
    -v "$PWD":/work \
    -v fts-xapian-rs-target:/tmp/target \
    -e CARGO_TARGET_DIR=/tmp/target \
    -e BENCH_COUNT="${BENCH_COUNT:-10000}" \
    -e BENCH_DELIVER="${BENCH_DELIVER:-200}" \
    -w /work \
    "$IMAGE" bash /work/bench/bench-container.sh)

{
    echo "# Benchmark: fts-xapian-rs vs. fts-xapian"
    echo
    echo "Erzeugt von \`bench/run.sh\` (Docker, Debian trixie, Dovecot 2.4.1, Xapian)."
    echo "Suchlatenz misst \`doveadm search\` inkl. Prozessstart; p50/p95/p99 über 10 Queries × 5 Wiederholungen."
    echo
    echo "$OUT"
    echo
    echo "Hinweise: Die Suchlatenz enthält den Start des \`doveadm\`-Prozesses (gleicher Anteil für beide Backends)."
    echo "Peak RSS ist die maximale Summe der RSS aller Dovecot-Prozesse (50-ms-Sampling). Zustellung misst"
    echo "\`doveadm save\` (kein LMTP-Sink). Beide laufen mit Default-Konfiguration (index_unknown_headers=no):"
    echo "Suchen auf unbekannte Header ohne index_unknown_headers und Mehr-Token-Suchen kosten die"
    echo "Kandidatenprüfung bzw. den exakten Scan. SEARCH TEXT wird über das kombinierte Header-/Body-Feld"
    echo "beantwortet."
    echo
    echo "Reproduzieren: \`BENCH_COUNT=10000 ./bench/run.sh\`"
} > bench/results.md
cat bench/results.md
