# nova-control-core

Rust backend for nova-control without a Tauri dependency. `state_path` resolves a
platform-specific state path. `fingerprint` creates or loads the control identity;
`status` reads its durable state. `pair` announces a control identity through a
callback containing its fingerprint and listener endpoint, then waits for a verified
binding. The callback provides the endpoint for `nova node add`; approve the control
with `nova node approve <id> --role control`. Pairing uses nova-pair's directory lock,
identity and bound-state storage.

`reset` matches nova-client: an unbound identity is retained unchanged, while a bound
identity is rotated and its binding removed. In either case status is `Pending`.
The control client API is not yet implemented.
