#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
mkdir -p "$tmp/home" "$tmp/bin"
for bin in nova-core nova nova-client; do
    printf '%s\n' '#!/bin/sh' 'if [ "${1:-}" = init ]; then mkdir -p "$3"; : > "$3/core.db"; fi' > "$tmp/bin/$bin"
    chmod +x "$tmp/bin/$bin"
done
HOME="$tmp/home" sh "$root/install.sh" --core --bin-dir "$tmp/bin" --name 192.0.2.2 --dry-run > "$tmp/dry"
[ ! -e "$tmp/home/.local" ]
grep -q 'init' "$tmp/dry"
HOME="$tmp/home" sh "$root/install.sh" --core --bin-dir "$tmp/bin" --name 192.0.2.2 > "$tmp/first"
[ -f "$tmp/home/.local/state/nova-core/core.db" ]
[ -x "$tmp/home/.local/bin/nova" ]
[ -f "$tmp/home/.config/systemd/user/nova-core.service" ]
HOME="$tmp/home" sh "$root/install.sh" --core --bin-dir "$tmp/bin" --name 192.0.2.2 > "$tmp/second"
! grep -q '^install\|^init' "$tmp/second"
HOME="$tmp/home" sh "$root/install.sh" --client --bin-dir "$tmp/bin" > "$tmp/client"
[ -x "$tmp/home/.local/bin/nova-client" ]
[ -f "$tmp/home/.config/systemd/user/nova-client.service" ]
! grep -q -- '--name' "$tmp/home/.config/systemd/user/nova-client.service"
grep -Fxq 'ExecStart=%h/.local/bin/nova-client --state-dir %h/.local/state/nova-client run --pair-listen ${NOVA_PAIR_LISTEN} $NOVA_CLIENT_ARGS' "$tmp/home/.config/systemd/user/nova-client.service"
grep -Fxq 'NOVA_CLIENT_ARGS=' "$tmp/home/.config/nova/client.env"
! grep -q '^NOVA_NAME=' "$tmp/home/.config/nova/client.env"
for unit in nova-parakeet.service nova-kokoro.service; do
    grep -Fxq 'MemorySwapMax=0' "$root/$unit"
    grep -Fxq 'CPUWeight=500' "$root/$unit"
done
printf '%s\n' 'installer tests passed'
