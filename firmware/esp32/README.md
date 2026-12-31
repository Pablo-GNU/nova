# ESP32 portable protocol (in progress)

The board receives its time zone from core and remembers it across restarts. Boards with older firmware show Spanish time until they are flashed.

The bundled [wake model](components/wake/model/README.md) is licensed under CC BY-NC-SA 4.0; a firmware image containing it is not for commercial use. For commercial use, train your own model using the [wake tooling](wake/README.md).

The wake engine uses [esp-tflite-micro](https://github.com/espressif/esp-tflite-micro)
(commit `131773e66a9860ae88a32bde952676af4615f338`, Apache-2.0) and
[esp-nn](https://github.com/espressif/esp-nn) (commit
`01a078669fa1d11576e79046a7fd14e7aba1f8dd`, Apache-2.0). Place the sources under
`target/wake/vendor` or set `NOVA_WAKE_VENDOR` to their parent directory.

Build the synthetic wake measurement with `NOVA_WAKE_SELFTEST=ON bash
firmware/esp32/build.sh`. The task logs feature and inference timings, reference
agreement and memory use; it does not record audio. A normal build omits it.

## Tailscale build and operation

`NOVA_TAILSCALE` defaults to `ON`: `bash firmware/esp32/build.sh` builds in
`firmware/esp32/build` with `sdkconfig.on`. Use `NOVA_TAILSCALE=OFF bash
firmware/esp32/build.sh` for `build-off` and `sdkconfig.off`; Settings then shows
Tailscale as unavailable. The ON build runs `microlink/fetch.sh` to fetch MicroLink
at commit `b454b160c47c33d2c59f0230964bfbda0a409945` and apply
`microlink/nova.patch`. MicroLink is an unofficial beta client; see
[third-party notices](../../THIRD_PARTY.md) and the [terminal guide](../../docs/esp-terminal.md#away-from-home-tailscale).

UI, network and snapshot buffers, the wake stream and MicroLink's network I/O stack
can use PSRAM. Keep DMA buffers and the wake task stack in internal memory; other
MicroLink task stacks remain internal. The patched network I/O and WireGuard manager
tasks run at priority 3, coordination and DERP transmit at 2, below `nova-wake` at 4.
Control and DERP TLS certificate verification remain enabled.

Useful serial lines include `nova-net: stored core addresses=... tunnel=...` (counts,
not addresses), `nova-net: home address reachable, switching`, and `tunnel: event=...`
with internal free/minimum/largest block, PSRAM free and `path=lan`, `tunnel` or
`none`. Tunnel init/start/stop failures include internal memory figures; startup
retries with backoff. Compare `wake:` `lost` and `max_us` during testing. Review logs
for sensitive data before sharing.

Nova unlink erases the key first; if interrupted, leftover pairing, pending and trust
records are cleared before pairing. The key's absence triggers a restart. Tailscale
unlink clears its own storage separately; Wi-Fi remains. See the
[unlinking guide](../../docs/esp-terminal.md#unlinking).
After unlinking Nova, the board pairs as a new device with a new name; the old device stays in core until revoked, and settings targeting it (such as quiet schedules) must be set again for the new device.

## Wi-Fi networks

The board saves up to eight networks after successful connections. At boot and after a
connection loss it tries the most recently used first, then scans and tries visible
saved networks strongest first; if none are visible it tries saved networks in turn
for hidden networks. Failed cycles retry with increasing delay.

Open Wi-Fi setup from settings or the offline screen, or select **Elegir otra red**
during the initial connection. Touch a saved network to connect without re-entering
its password; if the password is rejected, retry to enter a replacement. Saved
out-of-range networks are listed too. Touch **Olvidar** and confirm to remove one;
forgetting the connected network does not disconnect it. Captive portals are not
supported.

The complete saved-network list is committed as one NVS record; its successful write
decides whether an update is saved. The legacy single-credential record is maintained
for the previous firmware. On load, a changed legacy record can also be merged to
preserve a network saved by that firmware; the list records the legacy value it replaced.

Passwords stay in unencrypted flash until forgotten. NVS does not immediately wipe
old copies, so flash may retain password data after a network is forgotten.

## CPU and radio power policy

With `CONFIG_NOVA_POWER_SAVE=y`, a connected idle board whose screen is off or showing
a still dim clock can enter IDLE after five seconds. A dim screen with continuous
animation or redraw remains active; the clock's once-per-minute redraw does not.
IDLE permits the CPU to run at 80 MHz and selects Wi-Fi
minimum modem sleep. FULL holds the 160 MHz CPU lock and disables Wi-Fi modem sleep.
Wake, touch, button, connection setup and active voice restore FULL; automatic light
sleep is disabled. Wake detection and the TLS session remain enabled. On the installed
board the detector previously measured 6.45 ms average and 13.9 ms maximum per 30 ms
at 160 MHz. With DFS, the IDF RTOS creates a CPU_MAX lock per core (`components/esp_pm/
pm_impl.c:949-956`), releases it in the idle hook (`:981-995`) and reacquires it on
leaving idle via the ISR hook (`:720-725`, `:1005-1028`). Thus active tasks normally
run at 160 MHz and only CPU idle time can drop to 80 MHz; measure again on the board.

Disable `CONFIG_NOVA_POWER_SAVE` in the active `sdkconfig` (or use menuconfig) and
rebuild to retain fixed-frequency operation and `WIFI_PS_NONE`. Existing `sdkconfig`
values override `sdkconfig.defaults`. The default CPU frequency is 160 MHz and
`CONFIG_PM_DFS_INIT_AUTO` must remain disabled for the disabled policy.

The core uses the default 15-second application heartbeat (`crates/nova-core/src/
daemon/serve.rs:823-829`, `crates/nova-link/src/session.rs:31-46`). It reports offline
after three intervals without traffic, normally 45 seconds (`session.rs:22-33`,
`:520-540`), not after a separately configured count of missed WebSocket pongs.
The server has 10-second TLS/upgrade and hello deadlines and a 5-second base write
deadline (`crates/nova-link/src/lib.rs:44-76`). The client accepts 1–3600-second
heartbeat intervals and allows three intervals of silence (`components/nova/link.c:
326-333`, `:389-391`); it answers WebSocket ping with pong (`session_tls.c:455`).
The anticipated 100–300 ms DTIM delay is small relative to those defaults, but does
not prove delivery of unsolicited style, notice or quiet updates. Verify on the board.

Peripheral considerations for ESP-IDF 5.4.3 (paths below are relative to its root):

| Peripheral | Source and assessment |
| --- | --- |
| I2S microphone/speaker and DMA | `docs/en/api-reference/peripherals/i2s.rst:231-236`: driver locks clock during reads/writes; check continuous DMA on hardware. |
| SPI2 LCD and DMA | `docs/en/api-reference/system/power_management.rst:103-107` and `components/esp_driver_spi/src/gpspi/spi_master.c:1241`: SPI master takes an APB lock for transactions. |
| Touch I2C | Legacy driver creates and acquires an APB lock (`components/driver/i2c/i2c.c:381`, `:1574`); verify on hardware. |
| Octal PSRAM | `components/esp_psram/esp32s3/Kconfig.spiram:83-106,129-133` selects 40 MHz; `components/esp_psram/esp32s3/esp_psram_impl_octal.c:379-380` restores the selected MSPI clocks. Verify memory and inference on hardware. |
| UART log | `components/esp_driver_uart/src/uart.c:1491-1496`: driver operations use an APB lock; verify console output across transitions. |

The configured minimum is enforced in `components/esp_pm/pm_impl.c:452-455`; APB
is 80 MHz at the relevant operating points (see `docs/en/api-reference/system/inc/
power_management_esp32s3.rst`). No power meter measurement, temperature measurement,
or on-board latency or delivery test has been made. Compare the minute `power:`
`idle_s`, `full_s`, `state`, `raises`, `cpu_mhz` line with `wake:` `avg_us`, `max_us` and
`lost`, plus the user's impression. `raises` counts IDLE-to-FULL transitions.
`cpu_mhz` is sampled by a running task and reads
the 160 MHz maximum, not the idle frequency or idle residency. Check wake response,
server pushes and long-lived
TLS explicitly before treating the policy as validated.

## Automatic certificate renewal

The device renews its certificate automatically 20 days before expiry. The previous
certificate is kept until core accepts the new one on a subsequent connection.
For testing, build with `NOVA_RENEW_NOW=ON bash firmware/esp32/build.sh` to force one
renewal per boot. A normal build disables the hook.

With protocol minor 17 the board stores a signed successor CA in NVS and trusts both
anchors on later connections and renewals. Storage is deferred while audio is active;
repeated offers are acknowledged without rewriting. A further rotation is deferred
until the identity has moved to the successor and the older CA has expired. Pairing
clears the trust record; a full NVS erase also removes it.

The identity `nvs` partition remains at 0x9000 with size 0x13000: 19 pages,
with one reserved, provide at most 2,268 entries. The separate `trust` partition
starts at 0x820000 and is 0x20000 bytes: 32 pages provide at most 3,906 entries.
The measured 19,581-byte trust record needs about 613 data entries; the conservative
maximum record budget is 828 entries. A replacement needs space for the new blob
while the old blob still exists. Two maximum renewal blobs in `nvs` require 574
entries each, and a maximum 7,520-byte identity key requires 241; namespace entries
and fragmentation also consume space.

This change requires writing the partition table once as well as the app. From
`firmware/esp32`, after building, substitute the board's port for `PORT`:

```sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x8000 build/partition_table/partition-table.bin 0x20000 build/nova_terminal.bin
```

This command does not write the identity `nvs` partition at 0x9000. Subsequent
app-only updates do not need to rewrite the unchanged partition table.

Each completed voice turn logs one `voice: turn` line with its wake source and end reason.
`blocks`, `loud`, `started_ms`, `floor_rms` and `peak_rms` summarize endpoint detection.
`pre_rms`, `pre_tail_rms` and `sent` summarize pre-roll and transmitted sample counts.

The audio task services capture, the wake tap and playback in sequence. RX uses four
80-frame descriptors at 16 kHz: 20 ms nominal, or 15 ms allowing one descriptor
already full. A pre-roll copy at or above 15 ms is logged as potentially gapped,
not discarded: a short gap is acceptable and the core verifies the wake phrase.
This bound does not measure existing DMA backlog or prove whether samples were lost.
`wake: dropped reason` codes are 1 below cutoff, 2 voice start busy, 3 service
unavailable or busy, and 4 prelisten expired or capture unhealthy at adoption.
Capture-ring overflow or an I2S failure makes prelisten unhealthy and prevents adoption;
the timing warning itself does not. Prelisten expires after 1.9 seconds to bound
capture lifetime.

## Board voice controls

Once paired and connected, touch **Hablar** to start a voice turn. The screen shows
idle, listening, thinking, speaking, offline or an error. Touch **Cancelar** while
listening or thinking to stop the turn, or **Parar** while Nova is speaking to
interrupt it. The Wi-Fi button remains available; opening Wi-Fi setup cancels an
active listen. The screen shows the reply, or the transcript if no reply is available.

A short BOOT press, released within two seconds, performs the same action as the
central voice button when the voice screen is visible. Hold BOOT for two seconds to
run the local sound test. The voice service first releases
the audio hardware; the test records and plays back a short sample. It can be cancelled
from the screen. The voice service resumes after the test or an error.

The microphone mute button is saved across restarts. While muted, neither voice
listening nor the local sound test records audio. After a reply, follow-up listening
opens without another wake phrase, up to 10 consecutive turns; it stops after about
3 seconds without speech.

On 2026-12-25 the user connected Wi-Fi from the screen, paired with the live core,
and completed a spoken turn. The sound test with the service paused, short BOOT press,
reconnection, and long runs remain unverified on hardware.

The C11 frame codec, message builders, parser and bounded chunk reader are in
`components/nova`. Builders use caller-owned buffers; capacities include the
terminating NUL and returned lengths exclude it. ULIDs use caller entropy.
The reader uses caller-owned storage and drains oversized messages.
The portable identity module generates ML-DSA-87 keys, SPKI fingerprints and CSRs.
On ESP32, enable radio or bootloader entropy before initializing the identity RNG.

Run Linux sanitizer checks with `make -C firmware/esp32/host test` and verify
C messages with nova-proto using `make -C firmware/esp32/host interop`.
Run `make -C firmware/esp32/host test-board-config` for board crypto changes; the PC
uses 64-bit AES-GCM code, so its 32-bit branch and ESP hardware paths need board testing.
Interop also checks device CSRs and issued client certificates against nova-pki.
The portable bundle validator checks signatures, certificate chains, time and identity.
The server certificate check is deliberately stricter than rustls/webpki: it requires
explicit serverAuth, an ML-DSA-87 leaf key, a self-signed CA valid at the supplied time,
and exact SAN matches (no DNS wildcards). Rust accepts absent EKU, non-CA,
non-self-signed, pre-epoch, expired/not-yet-valid or unknown-critical-extension trust anchors,
wildcard DNS matches, a trailing dot in a requested DNS host, a NUL in an unrelated DNS SAN,
and other leaf key types.
`nova/ws.h` contains the bounded, transport-independent WebSocket codec.
`nova/pairing.h` handles the line-based pairing conversation and exposes a verified
bundle for durable commit before acknowledging it. `nova/pair_tls.h` serves one
connection over TLS using caller-supplied I/O, clocks, readiness and durable storage.
`nova/session_tls.h` opens a mutually authenticated client session using the stored
DER identity and CA. It verifies the exact server leaf for the dialled host and
caller-supplied time, and requires TLS 1.3, ML-KEM-1024 and TLS_AES_256_GCM_SHA384.
The caller initializes wolfSSL, keeps the transport alive until the session is freed,
and wipes its own private-key buffer when finished. The session owns wolfSSL's
private-key copy and frees it through wolfSSL's zeroing key cleanup. The ESP32 build
uses `SINGLE_THREADED`: only one task may use wolfSSL at a time, including pairing
and every session. The board serializes these operations through `crypto_lock`;
separate sessions do not make concurrent calls safe. The session
API handles the WebSocket upgrade, bounded messages and control frames. Incremental
sends permit a caller to bound each wait and incoming frame activity can be observed.
`nova/link.h` is an **incomplete experimental** session-policy layer: it covers local
availability states, connection, hello, heartbeat and basic backoff, but is not yet
ready for application integration. Certificate validity bounds currently come from
the credential callback and must match the verified certificate. The caller reports a
successful application reply with `nova_link_reply_ok`. Unknown-message handling and
policy-level real-core interop remain to be completed.
The existing Linux session interop test starts a real nova-core daemon on loopback and
checks hello/ack and rejection by another CA.
The host voice interop check also runs against a real loopback daemon. STT, TTS and the
brain are fake, and microphone sound is synthetic. It checks a complete voice turn,
silence with nothing heard, interruption during playback, cancellation while recording,
a spoken notification dialogue, and daemon loss during playback followed by reconnection.
It checks microphone and playback sample counts and hashes. Run it as part of
`make -C firmware/esp32/host interop` or with the board wolfSSL configuration as part of
`make -C firmware/esp32/host test-board-config`.
The board-config voice peer reports its peak wolfSSL allocation and the separately
allocated link and voice objects. This excludes cJSON, other allocations, the endpoint
object, peer test buffers and stacks; it is not a measurement of total device memory.
Interop needs an offline Cargo cache and `~/.cargo/bin`.
The parser uses ESP-IDF's cJSON; set `CJSON_DIR` to override its location.
Input is length-delimited; protocol nesting is limited to 32 and pairing to 128.
Identifier fields and
hello feature lists have fixed limits; human text is truncated with a flag.
Interpreted strings containing escaped NUL are rejected because cJSON uses
NUL-terminated C strings. cJSON hooks and parser error state are process-global.
