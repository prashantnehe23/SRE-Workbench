#!/usr/bin/env bash
# Fetch the OpenTelemetry demo at a pinned commit into fixtures/otel-demo/repo.
# Usage: scripts/fetch-fixture.sh <commit-sha-or-tag>
set -euo pipefail

REF="${1:?Give a commit SHA or release tag of open-telemetry/opentelemetry-demo}"
DEST="$(cd "$(dirname "$0")/.." && pwd)/fixtures/otel-demo"

rm -rf "$DEST/repo"
git clone --filter=blob:none https://github.com/open-telemetry/opentelemetry-demo.git "$DEST/repo"
git -C "$DEST/repo" checkout --quiet "$REF"
git -C "$DEST/repo" rev-parse HEAD > "$DEST/COMMIT"
echo "Fixture repository at $(cat "$DEST/COMMIT")"
