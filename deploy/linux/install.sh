#!/bin/sh
set -eu
umask 077
usage() { echo 'Usage: install.sh --core|--client --bin-dir DIR [--name CORE_DNS_OR_IP] [--enable] [--dry-run]'; }
mode= bin_dir= name= enable=false dry=false
while [ "$#" -gt 0 ]; do
    case "$1" in
        --core|--client) [ -z "$mode" ] || { usage >&2; exit 1; }; mode=${1#--}; shift ;;
        --bin-dir|--name) [ "$#" -ge 2 ] || { usage >&2; exit 1; }; key=$1; value=$2; shift 2; case "$key" in --bin-dir) bin_dir=$value ;; --name) name=$value ;; esac ;;
        --enable) enable=true; shift ;;
        --dry-run) dry=true; shift ;;
        --help) usage; exit 0 ;;
        *) usage >&2; exit 1 ;;
    esac
done
[ -n "$mode" ] && [ -n "$bin_dir" ] && [ -n "${HOME:-}" ] || { usage >&2; exit 1; }
[ "$mode" != core ] || [ -n "$name" ] || { echo '--name is required for core init' >&2; exit 1; }
source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case "$mode" in core) bins='nova-core nova' ;; client) bins='nova-client' ;; esac
for bin in $bins; do [ -f "$bin_dir/$bin" ] && [ -x "$bin_dir/$bin" ] || { echo "Missing executable: $bin_dir/$bin" >&2; exit 1; }; done
state=$HOME/.local/state/nova-$mode
units=$HOME/.config/systemd/user
config=$HOME/.config/nova
if ! $dry; then mkdir -p "$HOME/.local/bin" "$units" "$config" "$state"; chmod 700 "$state"; fi
copy_if_changed() {
    src=$1 dest=$2
    if [ ! -f "$dest" ] || ! cmp -s "$src" "$dest"; then
        echo "install $src -> $dest"
        if ! $dry; then cp "$src" "$dest"; fi
    fi
}
for bin in $bins; do copy_if_changed "$bin_dir/$bin" "$HOME/.local/bin/$bin"; done
copy_if_changed "$source_dir/nova-$mode.service" "$units/nova-$mode.service"
if [ ! -e "$config/$mode.env" ]; then
    echo "install $source_dir/$mode.env.example -> $config/$mode.env"
    if ! $dry; then cp "$source_dir/$mode.env.example" "$config/$mode.env"; fi
fi
if [ "$mode" = core ] && [ ! -e "$state/core.db" ]; then
    echo "init $state with server name $name"
    if ! $dry; then "$HOME/.local/bin/nova-core" init --state-dir "$state" --name "$name"; fi
fi
if $enable; then
    echo "systemctl --user daemon-reload; systemctl --user enable --now nova-$mode.service"
    if ! $dry; then systemctl --user daemon-reload; systemctl --user enable --now "nova-$mode.service"; fi
fi
echo "Edit $config/$mode.env before starting nova-$mode.service."
echo 'Pair: nova node add CLIENT_IP:PORT; compare nova-client fingerprint; nova node approve ID --fingerprint FINGERPRINT.'
