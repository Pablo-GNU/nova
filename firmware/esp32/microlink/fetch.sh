#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
DEST="$ROOT/target/microlink"
COMMIT=b454b160c47c33d2c59f0230964bfbda0a409945
PATCH="$ROOT/firmware/esp32/microlink/nova.patch"
patch_hash="$(sha256sum "$PATCH" | cut -d' ' -f1)"
mismatch() {
    echo 'target/microlink does not match the pinned source; delete that directory and run the build again.' >&2
    exit 1
}
if [[ -e "$DEST" ]]; then
    [[ -d "$DEST/.git" && -f "$DEST/.nova-stamp" ]] || mismatch
    head="$(git -C "$DEST" rev-parse HEAD 2>/dev/null)" || mismatch
    diff_hash="$(git -C "$DEST" diff --binary | sha256sum | cut -d' ' -f1)" || mismatch
    status="$(git -C "$DEST" status --porcelain --untracked-files=all)" || mismatch
    while IFS= read -r line; do
        [[ -z "$line" || "$line" == '?? .nova-stamp' || "$line" == ' '* ]] || mismatch
        [[ "$line" != '?? '* || "$line" == '?? .nova-stamp' ]] || mismatch
    done <<< "$status"
    [[ "$head" == "$COMMIT" && "$(<"$DEST/.nova-stamp")" == "$COMMIT $patch_hash $diff_hash" ]] || mismatch
    exit 0
fi
git clone https://github.com/CamM2325/microlink "$DEST"
git -C "$DEST" switch --detach "$COMMIT"
git -C "$DEST" apply "$PATCH"
diff_hash="$(git -C "$DEST" diff --binary | sha256sum | cut -d' ' -f1)"
printf '%s %s %s\n' "$COMMIT" "$patch_hash" "$diff_hash" > "$DEST/.nova-stamp"
