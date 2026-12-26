# ESP32 portable protocol (in progress)

The wake engine uses [esp-tflite-micro](https://github.com/espressif/esp-tflite-micro)
(commit `131773e66a9860ae88a32bde952676af4615f338`, Apache-2.0) and
[esp-nn](https://github.com/espressif/esp-nn) (commit
`01a078669fa1d11576e79046a7fd14e7aba1f8dd`, Apache-2.0). Place the sources under
`target/wake/vendor` or set `NOVA_WAKE_VENDOR` to their parent directory.

Build the synthetic wake measurement with `NOVA_WAKE_SELFTEST=ON bash
firmware/esp32/build.sh`. The task logs feature and inference timings, reference
agreement and memory use; it does not record audio. A normal build omits it.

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

The 0x13000-byte NVS partition has 19 pages of 126 entries; one page is reserved,
leaving at most 2,268 available entries. The conservative blob budget is 828 entries
for a maximum trust record and 574 for each of two maximum renewal blobs (1,976 total).
A maximum 7,520-byte identity key adds 241, leaving 51 for namespaces, Wi-Fi, UI and
other settings. A maximum 2,048-byte quiet configuration alone is budgeted at 67, so
all maxima cannot be guaranteed to fit together; fragmentation can further reduce space.
The board defers a trust write unless its available entries cover the two renewals.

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
