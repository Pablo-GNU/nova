# nova

nova is `nova-server`: a Rust control plane for my own machines. One **core** (homelab, user `nova`) plus **`nova-client`** satellites on other users, a Windows PC and its WSL, all on the LAN. Clients announce themselves but only join after manual approval from the core CLI; core then configures each client once and the client binds to that core only. The goal is to orchestrate services and control every system and agent from one place.

**Status: phase-1 implementation started.** The design is done; the `nova-proto` wire-protocol crate exists (`crates/nova-proto`), the rest of phase 1 is pending.

- [Voice approvals](docs/voice-approvals.md)
- [ESP32 voice terminal](docs/esp-terminal.md)
- [Quiet mode](docs/quiet-mode.md)
- [iPhone PWA](docs/pwa.md)
- Phase 1 design: [docs/design/phase-1.md](docs/design/phase-1.md)

Build: `cargo build` / `cargo test`.
