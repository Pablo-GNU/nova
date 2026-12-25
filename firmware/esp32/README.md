# ESP32 portable protocol (in progress)

The C11 frame codec, message builders, parser and bounded chunk reader are in
`components/nova`. Builders use caller-owned buffers; capacities include the
terminating NUL and returned lengths exclude it. ULIDs use caller entropy.
The reader uses caller-owned storage and drains oversized messages.
The portable identity module generates ML-DSA-87 keys, SPKI fingerprints and CSRs.
On ESP32, enable radio or bootloader entropy before initializing the identity RNG.

Run Linux sanitizer checks with `make -C firmware/esp32/host test` and verify
C messages with nova-proto using `make -C firmware/esp32/host interop`.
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
Interop needs an offline Cargo cache and `~/.cargo/bin`.
The parser uses ESP-IDF's cJSON; set `CJSON_DIR` to override its location.
Input is length-delimited; protocol nesting is limited to 32 and pairing to 128.
Identifier fields and
hello feature lists have fixed limits; human text is truncated with a flag.
Interpreted strings containing escaped NUL are rejected because cJSON uses
NUL-terminated C strings. cJSON hooks and parser error state are process-global.
