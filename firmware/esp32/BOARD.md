# FNK0104N firmware

This build is a UI prototype: scanning returns no networks and connection attempts time out.
It does not store credentials or connect to Wi-Fi.

With ESP-IDF 5.4.3 and its tools already installed, run `bash firmware/esp32/build.sh`.
The merged image is `firmware/esp32/build/nova-terminal-merged.bin`. With esptool
available, replace the port placeholder and flash it with:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x0 firmware/esp32/build/nova-terminal-merged.bin
```

The merged image includes the NVS region: flashing it overwrites stored Wi-Fi settings.
To update just the first application slot without overwriting NVS, use:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x20000 firmware/esp32/build/nova_terminal.bin
```

If OTA metadata selects another slot, erase only the OTA metadata to boot the first slot:

```sh
python -m esptool --chip esp32s3 --port PORT erase_region 0xf000 0x2000
```

To restore a verified full factory backup, verify its integrity before writing it at zero:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x0 FACTORY_BACKUP
```

Verify the chip and image before writing; do not burn eFuses. Flashing overwrites data.

Flash is unencrypted: someone with physical access could read a stored Wi-Fi password
once credential storage is implemented.
