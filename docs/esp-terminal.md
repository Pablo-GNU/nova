# ESP32 voice terminal

The board receives its time zone from core and remembers it across restarts. Boards with older firmware show Spanish time until they are flashed.

The Freenove FNK0104N board provides a 3.5-inch touch screen, microphone and speaker for Nova. Recognition, synthesis and the brain run on core; the board detects the wake phrase locally.

See the [printable terminal case](../hardware/esp32-case/README.md) for printing and assembly.

## First start

1. Select Wi-Fi on the board and enter its password on the screen. Wait for network time synchronization and the pairing screen; a valid clock is required.
2. On the core host, run `nova node add 192.0.2.20:PORT` using the address and port displayed by the board.
3. Compare the entire displayed fingerprint with the CLI output. Only if they match, run `nova node approve DEVICE_ID --fingerprint FINGERPRINT` using the returned ID and fingerprint.
4. Accept the paired screen. After unlinking Nova, the board restarts and shows the pairing screen again; use the new address and fingerprint and repeat these steps. Pairing is distinct from authority to approve actions: see [voice approvals](voice-approvals.md). You can change Wi-Fi from the board.

The private key is generated on the board. Flash is unencrypted: physical access can expose the key and Wi-Fi passwords. Revoke a lost board; do not burn eFuses without an explicit decision.

## Wi-Fi networks

The board remembers up to eight networks after successful connections. At boot and after a connection loss it tries the most recently used first, then scans and tries visible saved networks strongest first. If none are visible, it tries the saved networks in turn for hidden networks. It retries with an increasing delay if necessary.

Open Wi-Fi setup from the offline or settings screen, or touch **Elegir otra red** during the initial connection. Touch a saved network to connect; enter a new password if the saved one is rejected. Out-of-range saved networks are also listed. Touch **Olvidar** and confirm to remove one; forgetting the connected network does not disconnect it. Captive portals are not supported.

Passwords remain in unencrypted flash until forgotten. NVS does not immediately wipe old copies, so flash may retain previous password data even after a network is forgotten.

## Away from home (Tailscale)

With Tailscale enabled in the firmware, the board can reach core from another Wi-Fi network. In **Ajustes** → **Vínculos** → **Ver QR**, scan the QR with a phone and approve the board in Tailscale. **Ajustes** shows the Tailscale state; when connected it also shows the assigned IP and domain, for example `100.64.0.10` and `nova-terminal.example.ts.net` (long names may be shortened on screen).

The board tries the home address first, then the tunnel. Tailscale stays on at home too. When idle, the board checks for the home address and returns to it automatically when reachable. The idle screen says **NOVA · FUERA DE CASA** when Nova is connected through the tunnel, and **NOVA · EN CASA** otherwise.

Core must listen on its Tailscale address as well as its home address, and both must be in its certificate; see [Linux deployment](deploy-linux.md#homelab-core). Boards receive the addresses on pairing or certificate renewal. Disable key expiry for the board in Tailscale and restrict it to core's device port with a Tailscale access rule. This uses MicroLink, an unofficial beta Tailscale client; Nova's own mTLS and exact server name validation remain inside the tunnel.

## Unlinking

In **Ajustes** → **Vínculos**, each available unlink button asks for confirmation:

- **Desvincular** under Nova removes its local key, pairing and renewal/trust records; Tailscale stays linked.
- **Desvincular** under Tailscale removes its local tunnel identity; Nova stays linked. Approve the board again using the QR.
- **Desvincular completo** removes both links.

Saved Wi-Fi networks stay. When Nova's key is removed, the board restarts and returns to pairing; a Tailscale-only unlink can proceed to the QR without a restart. If a reset fails, the screen offers a retry rather than reporting success.

After unlinking Nova, the board pairs as a new device with a new name; the old device stays in core until revoked, and settings targeting it (such as quiet schedules) must be set again for the new device.

Cleanup is manual: on core run `nova node revoke ID` with the old Nova node ID when unlinking Nova, and remove the old machine from Tailscale when unlinking Tailscale. Local unlinking does not perform those remote removals.

## Talk and listen

Touch **Hablar**, or briefly press BOOT on the voice screen. Touch cancel while listening or thinking, or stop while speaking. Say **«oye Nova»** for hands-free activation. The on-board detector listens locally; no microphone audio is sent to core before activation. Once a wake listen is accepted, about 1.5 seconds of pre-roll and then live audio are sent to core. With protocol minor 16 or newer, core checks the Spanish transcription for a call to Nova, strips the wake phrase and discards an unconfirmed wake without starting a brain turn. Older negotiated versions do not have this second check.

The footer has three controls: the volume control cycles the speaker level, **Silenciar** silences it and **Sonido** restores the previous level, and **Micro** toggles the microphone. At 0% speech continues silently; this does not mute the microphone.

After a reply the board briefly listens for a follow-up without another wake phrase; silence ends it. The microphone button mutes recording, including wake detection and the local sound test, and stays muted across restarts. A long BOOT press runs a local audio test when unmuted.

After one minute idle the screen dims to a clock. During [quiet mode](quiet-mode.md) it turns off, but direct interaction can wake it. A pending approval or question produces a generic phone notice, not its contents; quiet suppresses it until quiet ends if still pending. Certificate renewal is automatic: the previous certificate remains available until core accepts the new one.

## Build and update

The build script expects ESP-IDF and its tools under `target/esp-spike`; wake vendor sources belong under `target/wake/vendor`, or set `NOVA_WAKE_VENDOR` to their parent directory. From the repository root:

```sh
bash firmware/esp32/build.sh
python -m esptool --chip esp32s3 --port PORT write_flash 0x20000 firmware/esp32/build/nova_terminal.bin
```

Replace `PORT` with the board's serial port. This writes only the first app partition, preserving Wi-Fi and pairing storage; it assumes a compatible existing partition layout and that the first slot is selected. Verify the chip, image and selected slot before flashing. The script also produces a merged image; do not flash that image at zero for a routine app-only update. See [board notes](../firmware/esp32/BOARD.md) for partition and recovery details.

## Serial log and troubleshooting

| Log text | Meaning |
|---|---|
| `Time synchronized` | Network time is ready. |
| `wake: heard mean=` | Local detector triggered; this does not prove core accepted the transcription. |
| `wake: preroll samples=` | Pre-roll copy and timing for a wake listen. |
| Core `wake node=... outcome=...` | Outcome and stream; audio duration, PCM peak/RMS and first 1.5 s peak/RMS diagnose capture quality. |
| Core `words=... word_index=... similarity=...` | Word count, zero-based match index, and rejected exact/near/far class: exact scans all words, near the first four; no speech text is logged. |
| `renewal stored` / `certificate promoted` | New certificate saved / accepted on a later connection. |
| `pending certificate refused; retrying previous certificate` | The board falls back to its previous credential. |
| `Disconnected reason=` | Wi-Fi disconnected; inspect the reason and network. |

| Symptom | Check |
|---|---|
| Pairing does not start | Wi-Fi and time synchronization; compare the address and fingerprint before approval. |
| Offline or no reply | Network, core availability and pairing; wait for reconnection. |
| No wake or recording | Unmute the microphone, check distance and noise, and inspect wake logs. A detector trigger can still fail core's second check. |
| Screen dark or no notice | Check quiet mode and idle state; touch the screen. Pending details appear on phone or PC. |
| Renewal fails | Check connectivity and time; inspect renewal logs. The previous certificate is retained until promotion. |

Avoid sharing serial logs without reviewing them for sensitive information.
