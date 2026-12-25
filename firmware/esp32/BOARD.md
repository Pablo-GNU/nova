# FNK0104N firmware

This build is a UI prototype: scanning returns no networks and connection attempts time out.
It does not store credentials or connect to Wi-Fi.

With ESP-IDF 5.4.3 and its tools already installed, run `bash firmware/esp32/build.sh`.
The merged image is `firmware/esp32/build/nova-terminal-merged.bin`. With esptool
available, replace the port placeholder and flash it with:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x0 firmware/esp32/build/nova-terminal-merged.bin
```

To restore factory firmware, verify the backup integrity and its recorded layout, then
replace the placeholders with its actual offset and file, repeating for each segment:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash OFFSET FACTORY_BACKUP
```

Verify the chip and image before writing; do not burn eFuses. Flashing overwrites data.

Flash is unencrypted: someone with physical access could read a stored Wi-Fi password
once credential storage is implemented.
