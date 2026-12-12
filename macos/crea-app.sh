#!/bin/bash
# Da copiare in macos/crea-app.sh di ogni programma: trova rustbox (la copia che usa
# cargo, locale o scaricata da GitHub) e ne lancia crea-app.sh nella cartella del programma.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fetch >/dev/null 2>&1 || true
RUSTBOX=$(cargo metadata --format-version 1 | jq -r '.packages[] | select(.name == "rustbox") | .manifest_path' | head -1)
exec bash "$(dirname "$RUSTBOX")/mac/crea-app.sh" "$@"
