#!/bin/sh
set -eu
umask 077
usage() { echo 'Usage: install-speech.sh [--enable]'; }
enable=false
while [ "$#" -gt 0 ]; do
    case "$1" in
        --enable) enable=true ;;
        --help) usage; exit 0 ;;
        *) usage >&2; exit 1 ;;
    esac
    shift
done
[ -n "${HOME:-}" ] || { echo 'HOME is required' >&2; exit 1; }
source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
base=$HOME/.local/share/nova-speech
units=$HOME/.config/systemd/user
mkdir -p "$base" "$base/whisper" "$base/piper" "$units"
if [ ! -x "$base/uv/bin/uv" ]; then
    python3 -m venv "$base/uv"
    "$base/uv/bin/python" -m pip install uv
fi
uv=$base/uv/bin/uv
"$uv" python install 3.12
if [ ! -x "$base/venv/bin/python" ]; then
    "$uv" venv --python 3.12 "$base/venv"
fi
"$uv" pip install --python "$base/venv/bin/python" wyoming-faster-whisper wyoming-piper
"$base/venv/bin/python" -c 'from importlib.metadata import version; print("wyoming-faster-whisper:", version("wyoming-faster-whisper")); print("wyoming-piper:", version("wyoming-piper"))'
voice_base=https://huggingface.co/rhasspy/piper-voices/resolve/main
for voice in es/es_ES/davefx/medium/es_ES-davefx-medium en/en_US/lessac/medium/en_US-lessac-medium; do
    name=${voice##*/}
    for suffix in onnx onnx.json; do
        dest=$base/piper/$name.$suffix
        if [ ! -f "$dest" ]; then
            echo "download $name.$suffix"
            curl -fL "$voice_base/$voice.$suffix" -o "$dest.part"
            mv "$dest.part" "$dest"
        fi
    done
done
"$base/venv/bin/python" -c 'import sys; from faster_whisper import WhisperModel; WhisperModel("small", compute_type="int8", download_root=sys.argv[1])' "$base/whisper"
copy_if_changed() {
    src=$1 dest=$2
    if [ ! -f "$dest" ] || ! cmp -s "$src" "$dest"; then
        echo "install $src -> $dest"
        cp "$src" "$dest"
    fi
}
for unit in nova-whisper.service nova-piper.service; do
    copy_if_changed "$source_dir/$unit" "$units/$unit"
done
systemctl --user daemon-reload
if $enable; then
    systemctl --user enable nova-whisper.service nova-piper.service
    systemctl --user restart nova-whisper.service nova-piper.service
fi
