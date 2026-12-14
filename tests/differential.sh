#!/usr/bin/env bash
# Host-side runner for the differential test (FTS backend vs. plain scan).
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGE="${E2E_IMAGE:-fts-xapian-rs-dev}"
DOCKERFILE="${E2E_DOCKERFILE:-docker/Dockerfile}"
if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    docker build -f "$DOCKERFILE" -t "$IMAGE" docker/
fi
VOLUME="${E2E_TARGET_VOLUME:-fts-xapian-rs-target}"
docker volume create "$VOLUME" >/dev/null

docker run --rm \
    -v "$PWD":/work \
    -v "$VOLUME":/tmp/target \
    -e CARGO_TARGET_DIR=/tmp/target \
    -e DIFF_COUNT="${DIFF_COUNT:-2000}" \
    -w /work \
    "$IMAGE" bash /work/tests/differential-container.sh
