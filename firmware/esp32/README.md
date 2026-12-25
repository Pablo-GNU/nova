# ESP32 portable protocol (in progress)

The C11 frame codec, message builders and bounded chunk reader are in
`components/nova`. Builders use caller-owned buffers; capacities include the
terminating NUL and returned lengths exclude it. ULIDs use caller entropy.
The reader uses caller-owned storage and drains oversized messages.

Run Linux sanitizer checks with `make -C firmware/esp32/host test` and verify
C messages with nova-proto using `make -C firmware/esp32/host interop`.
Interop needs an offline Cargo cache and `~/.cargo/bin`.

Incoming JSON parsing is not yet implemented.
