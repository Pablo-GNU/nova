#!/bin/sh
set -eu
umask 077

# Update these together using values verified on the homelab.
UV_VERSION=0.13.17
WHISPER_PKG_VERSION=3.13.0
PIPER_PKG_VERSION=2.5.7
PIPER_VOICES_REV=890beba2eedb4aa016bdea94cd4f8b0b47dfd359
ES_ONNX_SHA256=d2c9224e122321aac3c33343957fff4d0f465226cb74c66b0f520ca3f8c0dd07
ES_JSON_SHA256=7d82d069eccca0f87963bd23c33166fe1ef6d24a6b231543931bfe692397f256
EN_ONNX_SHA256=5efe09e69902187827af646e1a6e9d269dee769f9877d17b16b1b46eeaaf019f
EN_JSON_SHA256=efe19c417bed055f2d69908248c6ba650fa135bc868b0e6abb3da181dab690a0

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
missing=false
for pin in UV_VERSION WHISPER_PKG_VERSION PIPER_PKG_VERSION PIPER_VOICES_REV ES_ONNX_SHA256 ES_JSON_SHA256 EN_ONNX_SHA256 EN_JSON_SHA256; do
    eval "value=\$$pin"
    case "$value" in
        *'__FILL__'*|'') echo "Set $pin in install-speech.sh" >&2; missing=true ;;
    esac
done
if $missing; then exit 1; fi
[ -n "${HOME:-}" ] || { echo 'HOME is required' >&2; exit 1; }
source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
base=$HOME/.local/share/nova-speech
units=$HOME/.config/systemd/user
mkdir -p "$base" "$base/whisper" "$base/piper" "$units"
if [ ! -x "$base/uv/bin/uv" ]; then
    python3 -m venv "$base/uv"
fi
"$base/uv/bin/python" -m pip install "uv==$UV_VERSION"
uv=$base/uv/bin/uv
"$uv" python install 3.12
if [ ! -x "$base/venv/bin/python" ]; then
    "$uv" venv --python 3.12 "$base/venv"
fi
"$uv" pip install --python "$base/venv/bin/python" "wyoming-faster-whisper==$WHISPER_PKG_VERSION" "wyoming-piper==$PIPER_PKG_VERSION"
"$base/venv/bin/python" -c 'from importlib.metadata import version; print("wyoming-faster-whisper:", version("wyoming-faster-whisper")); print("wyoming-piper:", version("wyoming-piper"))'
voice_base=https://huggingface.co/rhasspy/piper-voices/resolve/$PIPER_VOICES_REV
install_voice_file() {
    voice=$1 suffix=$2 checksum=$3
    name=${voice##*/}
    dest=$base/piper/$name.$suffix
    if [ -f "$dest" ] && printf '%s  %s\n' "$checksum" "$dest" | sha256sum -c -; then
        return
    fi
    echo "download $name.$suffix"
    candidate=$(mktemp "$dest.part.XXXXXX")
    if ! curl -fL "$voice_base/$voice.$suffix" -o "$candidate"; then
        rm -f -- "$candidate"
        exit 1
    fi
    if ! printf '%s  %s\n' "$checksum" "$candidate" | sha256sum -c -; then
        echo "SHA-256 verification failed: $candidate" >&2
        rm -f -- "$candidate"
        exit 1
    fi
    mv "$candidate" "$dest"
}
es_voice=es/es_ES/davefx/medium/es_ES-davefx-medium
en_voice=en/en_US/lessac/medium/en_US-lessac-medium
install_voice_file "$es_voice" onnx "$ES_ONNX_SHA256"
install_voice_file "$es_voice" onnx.json "$ES_JSON_SHA256"
install_voice_file "$en_voice" onnx "$EN_ONNX_SHA256"
install_voice_file "$en_voice" onnx.json "$EN_JSON_SHA256"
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
