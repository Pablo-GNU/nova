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

## Pairing

1. On the board, choose a Wi-Fi network and enter its password if needed. Wait for
   `Emparejar con Nova`. The board must obtain its internet time before pairing.
2. On the Nova host, run `nova node add <address:port>` using the address shown on the board.
3. Compare the full fingerprint reported by Nova with the board's groups of four. If they
   match, run `nova node approve <id> --fingerprint <fingerprint>` using Nova's pending ID and
   the matching fingerprint. Do not approve a mismatch.
4. The board displays `Emparejada` and its node ID. Tap `Aceptar` or wait ten seconds.
   `Cambiar wifi` remains available to select another network.

## Display

GPIO41 controls the display backlight. LEDC low-speed timer 0 and channel 0 drive it
at 20 kHz from the crystal clock, with a 10-bit squared brightness curve. The backlight
stays off until the first frame is flushed. PWM dims the backlight; display sleep is a
separate operation and callers should redraw after wake. Screen power policy is not yet
connected to the application, so automatic dimming and sleep are not active yet.

## Audio

The ES8311 codec is at I²C `0x18` on the shared touch bus, SDA38/SCL39. Audio uses
I2S0 at 16 kHz and 16 bits: MCLK17, BCLK18, WS21, output GPIO15, input GPIO16.
The I2S slots must remain **stereo**: capture keeps the left slot and playback copies
mono into both slots. The amplifier enable on GPIO1 is active low.

For the local audio test, hold BOOT for two seconds. The board records three seconds,
then plays the recording once; it shows `Te escucho` and `Hablando` during the test.
This works without Wi-Fi or pairing. The test normalizes playback to a peak near 70%,
with a 24× limit and a low-level noise gate. It logs the original levels, applied gain,
buffer counts and I/O retry count, not samples. The on-screen volume is saved after one
second without changes and defaults to 70 if unavailable or invalid. The voice session
is not connected yet.

Flash is unencrypted: someone with physical access could read the stored Wi-Fi password
and private key.
