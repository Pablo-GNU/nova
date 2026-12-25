# FNK0104N firmware

With ESP-IDF 5.4.3 and its tools already installed, run `bash firmware/esp32/build.sh`.
The merged image is `firmware/esp32/build/nova-terminal-merged.bin`. With esptool
available, replace the port placeholder and flash it with:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x0 firmware/esp32/build/nova-terminal-merged.bin
```

The partition layout has changed: this version requires a one-off full flash. The merged
image includes the NVS region, so flashing it overwrites stored Wi-Fi settings.
NVS occupies `0x9000`–`0x1bfff`, PHY data `0x1c000`–`0x1cfff`, and OTA metadata
`0x1d000`–`0x1efff`. The application slots start at `0x20000` and `0x420000`.
To update just the first application slot without overwriting NVS, use:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x20000 firmware/esp32/build/nova_terminal.bin
```

If OTA metadata selects another slot, erase only the OTA metadata to boot the first slot:

```sh
python -m esptool --chip esp32s3 --port PORT erase_region 0x1d000 0x2000
```

To restore a verified full factory backup, verify its integrity before writing it at zero:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x0 FACTORY_BACKUP
```

Verify the chip and image before writing; do not burn eFuses. Flashing overwrites data.

Flash is unencrypted: someone with physical access could read the stored Wi-Fi password.
