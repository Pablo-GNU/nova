#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
DEST="$ROOT/target/microlink"
COMMIT=b454b160c47c33d2c59f0230964bfbda0a409945
PATCH="$ROOT/firmware/esp32/microlink/nova.patch"
stamp="$COMMIT $(sha256sum "$PATCH" | cut -d' ' -f1)"
if [[ -f "$DEST/.nova-stamp" ]] && [[ "$(<"$DEST/.nova-stamp")" == "$stamp" ]]; then exit 0; fi
if [[ -e "$DEST/.nova-stamp" ]]; then
    git -C "$DEST" reset -q --hard "$COMMIT"
    git -C "$DEST" clean -fdq
fi
if [[ ! -d "$DEST" ]]; then
    git clone https://github.com/CamM2325/microlink "$DEST"
fi
git -C "$DEST" checkout -q "$COMMIT"
[[ "$(git -C "$DEST" rev-parse HEAD)" == "$COMMIT" ]]
git -C "$DEST" apply "$PATCH"
printf '%s\n' "$stamp" > "$DEST/.nova-stamp"
