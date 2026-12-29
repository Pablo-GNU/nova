#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
S="$(cd ../../target/esp-spike && pwd)"
T="$S/idf-tools"
export IDF_PATH="$S/esp-idf" IDF_TOOLS_PATH="$T" IDF_PYTHON_ENV_PATH="$T/python_env/idf5.4_py3.13_env" ESP_IDF_VERSION=5.4 ESP_ROM_ELF_DIR="$T/tools/esp-rom-elfs/20241011/"
export PATH="$IDF_PYTHON_ENV_PATH/bin:$T/tools/cmake/3.30.2/bin:$T/tools/ninja/1.12.1:$T/tools/xtensa-esp-elf/esp-14.2.0_20250730/xtensa-esp-elf/bin:$T/tools/riscv32-esp-elf/esp-14.2.0_20250730/riscv32-esp-elf/bin:$T/tools/esp32ulp-elf/2.38_20240113/esp32ulp-elf/bin:$IDF_PATH/tools:$PATH"
export IDF_COMPONENT_MANAGER=0
mode="${NOVA_TAILSCALE:-ON}"
case "$mode" in ON) dir=build; config="$PWD/sdkconfig.on"; bash microlink/fetch.sh;; OFF) dir=build-off; config="$PWD/sdkconfig.off";; *) echo 'NOVA_TAILSCALE must be ON or OFF' >&2; exit 2;; esac
if [[ ! -e "$config" ]]; then
    if [[ -e sdkconfig ]]; then cp sdkconfig "$config"; else cp sdkconfig.defaults "$config"; fi
fi
python - "$config" "$mode" sdkconfig.tailscale <<'PY'
import re, sys
config, mode, overlay = sys.argv[1:]
extra = 'CONFIG_SPIRAM_ALLOW_BSS_SEG_EXTERNAL_MEMORY=y\n'
if mode == 'ON':
    with open(overlay) as f: extra += f.read()
names = set(re.findall(r'^(?:# )?(CONFIG_[A-Za-z0-9_]+)(?:=| is not set)', extra, re.M))
with open(config) as f: lines = f.readlines()
with open(config, 'w') as f:
    f.writelines(line for line in lines if not any(line.startswith(n + '=') or line.startswith('# ' + n + ' is not set') for n in names))
    f.write('\n' + extra)
PY
vendor_args=()
if [[ -n "${NOVA_WAKE_VENDOR:-}" ]]; then vendor_args+=("-DNOVA_WAKE_VENDOR=$NOVA_WAKE_VENDOR"); fi
idf.py -B "$dir" -D SDKCONFIG="$config" -D NOVA_TAILSCALE="$mode" -DNOVA_RENEW_NOW="${NOVA_RENEW_NOW:-OFF}" -DNOVA_WAKE_SELFTEST="${NOVA_WAKE_SELFTEST:-OFF}" "${vendor_args[@]}" reconfigure
ninja -C "$dir" -j 2
python -m esptool --chip esp32s3 merge_bin -o "$dir/nova-terminal-merged.bin" --flash_mode dio --flash_size 16MB 0x0 "$dir/bootloader/bootloader.bin" 0x8000 "$dir/partition_table/partition-table.bin" 0x20000 "$dir/nova_terminal.bin"
