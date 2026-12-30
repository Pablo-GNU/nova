<div align="center">

# Nova

A personal assistant that connects your devices to one core, with you in control of sensitive actions.

[Quick start](#quick-start) · [Devices](#devices-and-interfaces) · [Commands](#everyday-commands) · [Security](#security-in-short) · [Development](#development) · [Contributing](#contributing) · [Documentation](#documentation)

</div>

## What Nova does

| Ability | Where and how |
| --- | --- |
| Voice | Say «Hey Nova» (or «Oye Nova») to the board, or hold the microphone button in the control app or PWA. |
| Chat | Write to Nova in the Windows app or PWA; revisit conversations and their history. |
| Files | Send and receive files through control, with previews for supported files. |
| Machines | Run commands and work with coding sessions on paired machines; clients join only after manual approval. |
| Remote desktop | Request control of a desktop; a person must accept the request before control starts. |
| Scheduled tasks | Configure and manage scheduled work from control. |
| Notifications | Receive attention notices on control devices, including push on the installed iPhone PWA. |
| Quiet mode | Suppress interruptions for devices now or on a weekly schedule. |
| Integrations | Configure MCP servers and email accounts from control; search and read mail, or request sending, replying and deletion. |
| Secrets | Store named secrets for approved destinations without giving their values to the model. |
| Administration | Manage core and devices from a separate private-LAN web interface. |

Clients execute with the permissions of their operating-system user. Only connect machines you trust.

## How it fits together

```mermaid
flowchart LR
    CLI[Operator CLI] --> Core[Nova core]
    Linux[Linux clients] <--> Core
    Windows[Windows client and control app] <--> Core
    PWA[iPhone PWA over Tailscale] <--> Core
    Board[ESP32 board over LAN or Tailscale] <--> Core
    Web[Administration web on LAN] --> Core
    Core <--> Brain[Gentle Shell brain]
```

| Component | Where it runs | Source |
| --- | --- | --- |
| Core and operator CLI | Linux server, as the core user | `crates/nova-core`, `crates/nova-cli` |
| Client | Linux or Windows, as the target user; WSL can be a child | `crates/nova-client` |
| Control app | Windows desktop | `apps/nova-control`, `crates/nova-control-*` |
| PWA | iPhone Home Screen; pages served by core | `apps/nova-pwa` |
| Board | ESP32 voice terminal | `firmware/esp32` |
| Administration web | Core's private LAN listener | `crates/nova-core` |
| Brain | Sandboxed process on the core host | `crates/nova-core` |

## Requirements

- Rust and Cargo with edition 2021 support, plus the platform build dependencies. The workspace does not pin a Rust toolchain.
- Node.js to build and test the web pages, and for brain setup; the brain also requires bubblewrap on Linux.
- A systemd user manager for the documented Linux services; Windows uses a logon task.
- Tailscale on core and iPhone, with MagicDNS and HTTPS certificates enabled, for the PWA.
- Optional speech services: faster-whisper and Piper on the core host for voice; [Parakeet](deploy/linux/parakeet.md) is an optional faster speech recognizer. Text and core operation do not require them. See [Linux deployment](docs/deploy-linux.md#speech-services-voice).
- A configured brain provider and its credentials for answers. Network and build requirements vary by component; see the linked deployment guides.

## Quick start

This path uses Linux user services and a separate Linux client. Addresses are examples: replace them with addresses on your trusted network. Do not expose the listeners to the internet.

1. Clone this repository, enter the checkout and build:

   ```sh
   git clone https://github.com/Pablo-GNU/nova.git nova
   cd nova
   cargo build --release
   export BIN_DIR="$PWD/target/release"
   ```

2. As the core user, initialize and install the core. Save its printed fingerprint securely. The installer initializes only when no core database exists; it does not start the service by default.

   ```sh
   sh deploy/linux/install.sh --core --bin-dir "$BIN_DIR" --name 192.0.2.10
   ```

   Set `NOVA_LISTEN=192.0.2.10:7443` in `~/.config/nova/core.env` to the actual local address matching the certificate name. Restrict its firewall to trusted clients. Then start the service:

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now nova-core.service
   ```

3. Set up the brain as the core user and connect a provider using its sign-in flow. Setup requires Node.js and bubblewrap; it downloads the launcher.

   ```sh
   ~/.local/bin/nova-core brain setup
   ~/.local/bin/nova-core brain shell
   ```

   Alternatively connect a provider from the administration web's **Cerebro** page. See [Linux troubleshooting](docs/deploy-linux.md#troubleshooting) if the brain is unavailable.

4. On the client machine, copy the Linux build and checkout there, set `BIN_DIR` to the directory containing the binaries, and run as the user whose files the client may access:

   ```sh
   sh deploy/linux/install.sh --client --bin-dir "$BIN_DIR"
   ```

   Set `NOVA_PAIR_LISTEN=192.0.2.20:7444` in `~/.config/nova/client.env` to the client's actual reachable address. Temporarily allow that port only from core, then start the client:

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now nova-client.service
   ```

   An unpaired listener can be claimed by a reachable peer: keep this window short.

5. On core, add and inspect the pending client. On the client, obtain its fingerprint independently; compare the entire value over a trusted channel. Approve only a match, replacing the placeholders with the displayed values:

   ```sh
   # On core
   ~/.local/bin/nova node add 192.0.2.20:7444
   ~/.local/bin/nova node list --pending
   # On the client
   ~/.local/bin/nova-client fingerprint
   # On core, after comparing fingerprints
   ~/.local/bin/nova node approve NODE_ID --fingerprint FINGERPRINT
   ~/.local/bin/nova node list
   ~/.local/bin/nova ask "Hello, Nova"
   ```

   Once connected, `nova node list` should show the approved client as online, for example:

   ```text
   ID           PARENT  ROLE  STATUS  LAST SEEN
   workstation  -       node  online  2026-12-28 12:00:00
   ```

   An answer to the question confirms the brain is responding. Remove the temporary client firewall rule after pairing. Check the client's pinned core fingerprint against the saved core fingerprint with `nova-client status`. For fixed service state paths, non-default `XDG_STATE_HOME`, linger and recovery, follow [Linux deployment](docs/deploy-linux.md).

## A first conversation

Try a request in chat or by voice, using your own node IDs and paths:

- «¿Qué máquinas están conectadas?» / “Which machines are connected?”
- «Lista los archivos de mi carpeta de documentos en workstation.» / “List the files in my documents folder on workstation.”
- «Abre una sesión de programación en workstation.» / “Open a coding session on workstation.”
- «Quiero controlar el escritorio de workstation.» / “I want to control the desktop on workstation.”

For sensitive requests, Nova can ask an authorized phone or PC for approval before proceeding; remote desktop requires a person to accept. Some operations may be refused instead, and board voice cannot approve. Read [voice requests and approvals](docs/voice-approvals.md) for the distinctions.

## Devices and interfaces

### Linux clients

Clients reconnect to core and operate as the installed user. Pair each manually and verify fingerprints. [Install and troubleshoot Linux clients](docs/deploy-linux.md#each-linux-client).

### Windows client and app

The Windows client runs at user logon and can relay a WSL child; the control app provides chat and desktop interaction. [Windows deployment](docs/deploy-windows.md) and [control app](apps/nova-control/README.md).

### iPhone PWA

Build the pages, configure the Tailscale listener, install from Safari's **Compartir** → **Añadir a pantalla de inicio**, then pair using a one-use code. Notifications require permission. [PWA guide](docs/pwa.md).

### Board

The ESP32 terminal supports pairing and voice turns, on the home network or through Tailscale. Hardware, firmware, setup and validation are described in [ESP32 terminal](docs/esp-terminal.md) and [firmware](firmware/esp32/README.md).

### Administration web

The optional HTTPS web listener is for the private home LAN, not Tailscale or the public internet. Configure credentials on the core and verify the certificate fingerprint in the browser. [Administration web setup](docs/deploy-linux.md#administration-web).

### Voice

Install the optional speech services on core and grant microphone access on the control device. Sensitive approvals have additional rules. [Voice approvals](docs/voice-approvals.md) · [speech setup](docs/deploy-linux.md#speech-services-voice).

### Quiet mode

Suppress interruptions for selected devices or on a weekly schedule; inspect and change it from a control interface or CLI. [Quiet mode guide](docs/quiet-mode.md).

## Everyday commands

Run `nova` as the core user. Use `--state-dir` if the default differs from the service's state directory. Use `nova --help` and subcommand help for all options.

| Command | Purpose |
| --- | --- |
| `nova ask "Hello"` | Ask the brain a question |
| `nova node list` | List approved nodes |
| `nova node list --pending` | Review pending nodes |
| `nova node add ADDRESS` | Contact an unpaired client |
| `nova node approve ID --fingerprint FINGERPRINT` | Approve a verified client |
| `nova node revoke ID` | Revoke and disconnect a node |
| `nova inventory NODE` | Show stored inventory |
| `nova exec NODE -- COMMAND` | Run a command on a node |
| `nova fs ls NODE PATH` | List a remote directory |
| `nova session list NODE` | List sessions on a node |
| `nova attention list` | List attention items |
| `nova quiet status` | Show quiet mode status |
| `nova pwa code` | Generate a one-use PWA pairing code |
| `nova approvals devices` | List control devices and whether each may approve |
| `nova approvals allow ID` | Allow a control device to approve |
| `nova web status` | Inspect web credential status |
| `nova web password` | Set web credentials interactively |

## Security in short

- Pairing requires an operator to compare the client fingerprint and approve it. A newly paired control device does not automatically gain approval authority. Keep pairing listeners restricted and short-lived.
- The device port uses TLS 1.3 with ML-DSA-87 certificates, ML-KEM-1024 key exchange, AES-256-GCM and SHA-384 fingerprints. These post-quantum algorithms do **not** describe the browser-facing ports: browsers do not support those device certificates. The PWA uses ordinary web TLS with a Tailscale certificate; the administration web uses ordinary web TLS with its own core-generated, self-signed certificate. Verify the latter's fingerprint. The device stack uses draft TLS codepoints and a non-FIPS-validated implementation; interoperability or certification is not promised. See [phase 1 security design](docs/design/phase-1.md).
- Secrets are sealed in core's database with a separate key in core state; the sandboxed brain uses names rather than receiving vault values. Secret destinations must be approved. Protect the entire core state and backups.
- The administration web cannot approve or answer permission requests, grant approval rights, or reveal vault values. It is not a public-facing service.
- Approval is not a substitute for OS isolation or trust: clients have their user's privileges, and networked services and external providers have their own risks.

## Development

| Path | Contents |
| --- | --- |
| `crates/` | Rust workspace: core, protocol, transport, PKI, client, CLI and control libraries |
| `apps/nova-control/` | Tauri desktop app and shared interface |
| `apps/nova-pwa/` | PWA pages, build and tests |
| `firmware/esp32/` | Board firmware and host tests |
| `deploy/` | Linux and Windows deployment scripts and service definitions |
| `docs/` | Guides and design documents |

From the repository root, build and run the Rust and JavaScript suites:

```sh
cargo build
cargo test --workspace
node --test apps/nova-control/tools/*.cjs
node --test apps/nova-pwa/test/*.mjs
node --test crates/nova-core/web/tools/test-*.cjs
node apps/nova-pwa/build.mjs
```

The Rust workspace suite covers the core, client, protocol and control libraries; the control Node suite checks the shared interface; the PWA suite checks its build, pairing, audio and browser behavior; and the administration-web suite checks its pages and interactions. To narrow a Rust run, use `cargo test -p nova-cli` for one crate or `cargo test -p nova-cli TEST_NAME` for a test-name filter. For one JavaScript test file, use `node --test apps/nova-pwa/test/pair.mjs`.

For the Windows Tauri app, use a Windows development environment with its prerequisites; from `apps/nova-control/src-tauri`, run `cargo test --locked` and `cargo build --release --locked`. That suite covers the native app; see [control app](apps/nova-control/README.md) and [Windows deployment](docs/deploy-windows.md). Board-specific builds and host tests are in the [firmware guide](firmware/esp32/README.md).

## Contributing

Everyone is welcome to report problems, propose ideas, and open pull requests. See [Contributing](CONTRIBUTING.md) to get started and [Security](SECURITY.md) for private vulnerability reports.

## Core settings and ports

The Linux user service reads `~/.config/nova/core.env`. Examples must be replaced with actual addresses; restrict access with your firewall. [Configuration details](docs/deploy-linux.md).

| Setting | Purpose and default or example | Who can reach it |
| --- | --- | --- |
| `NOVA_LISTEN` | Device port passed by the service to `--listen`; installed example `127.0.0.1:7443`, or `192.0.2.10:7443` for LAN | Approved devices connect here; restrict network access to trusted devices. Each advertised address must be in the server certificate. |
| `NOVA_ADMIN_LISTEN` | Administration web; off by default, e.g. `192.0.2.10:8443` | Private home LAN only, not Tailscale or public internet. |
| `NOVA_ADMIN_NET` | Allowed web peer IPv4 CIDR; defaults to the listener's /24 | Limits administration web peers; not a listener. |
| `NOVA_PWA_LISTEN` | PWA HTTPS listener; off by default, e.g. `100.64.0.10:8444` | Tailscale IPv4 only; do not forward the port. |
| `NOVA_PWA_NAME` | Core's Tailscale DNS certificate name, e.g. `nova.example.ts.net` | Required with the PWA listener; the name appears in public certificate-transparency logs. |
| `NOVA_PWA_PAGES` | Absolute directory containing built PWA pages, e.g. `/opt/nova/pwa-pages` | Read by core, not a network port; keep ownership and permissions safe as in the [PWA guide](docs/pwa.md#prepare-the-server). |

## Updating and backup

For the Linux user-service installation, keep a private, consistent backup before upgrading. Stop core before copying its state so the SQLite database and associated files are not captured mid-write. Preserve the **entire** `~/.local/state/nova-core` directory together: it includes the database, CA and server identities, secrets key, brain and PWA state. Also back up `~/.config/nova/core.env`, the installed `nova-core` and `nova` binaries, and client state separately. The PWA pages directory is separate from core state: back up or rebuild it too.

1. Build the new binaries from the checkout with `cargo build --release` and set `BIN_DIR` to its `target/release` directory.
2. Stop core with `systemctl --user stop nova-core.service`, then make the private backups above, including the previous binaries. Keep backups off shared storage or protect them equivalently to the originals.
3. Run `sh deploy/linux/install.sh --core --bin-dir "$BIN_DIR" --name 192.0.2.10` with the actual certificate name. The installer preserves existing state and environment; it does not start the service by default. Update PWA pages separately if used, following the [PWA guide](docs/pwa.md#prepare-the-server).
4. Run `systemctl --user daemon-reload` and `systemctl --user start nova-core.service`. Check `systemctl --user status nova-core.service`, `nova node list` and `nova ask "Hello, Nova"`. Upgrade clients separately using the [Linux](docs/deploy-linux.md#upgrade-and-uninstall) or [Windows](docs/deploy-windows.md#status-upgrade-uninstall) instructions.
5. If going back, stop the service and assess version and database compatibility before restoring matching previous binaries and, if necessary, the consistent state backup. Restoring old state loses changes made since the backup; never overwrite it blindly. Brain launcher rollback is not guaranteed by core.

## Troubleshooting

| Symptom | Likely cause and next step |
| --- | --- |
| Client is not reachable for pairing | Check its listener address, temporary firewall rule and whether it is already bound; see [Linux troubleshooting](docs/deploy-linux.md#troubleshooting). |
| Brain unavailable | Setup, provider sign-in or startup may have failed; inspect the core journal and [brain troubleshooting](docs/deploy-linux.md#troubleshooting). |
| Web certificate warning | The administration web uses a self-signed certificate; compare its fingerprint with `nova web status` as in [web setup](docs/deploy-linux.md#administration-web). |
| PWA cannot connect | Check Tailscale, MagicDNS, the configured listener and name, then [PWA troubleshooting](docs/pwa.md#if-something-fails). |
| No iPhone notifications | Open the installed PWA and check notification permission; see [PWA troubleshooting](docs/pwa.md#if-something-fails). |
| No board wake or voice | Unmute the microphone and check speech services, permissions and logs; see [board troubleshooting](docs/esp-terminal.md#serial-log-and-troubleshooting) and [speech setup](docs/deploy-linux.md#speech-services-voice). |

## Known limits

- Client discovery is manual; an unpaired listener must be protected during pairing. Client `status` reports durable pairing, not live connectivity.
- The administration web and PWA have different network boundaries and must be configured separately.
- Voice depends on speech services and device permissions; a configured provider is needed for brain answers.
- Board hardware, power and connectivity behavior require device-specific validation; see the firmware guide.

## Documentation

- [Linux deployment](docs/deploy-linux.md) · [Windows deployment](docs/deploy-windows.md)
- [iPhone PWA](docs/pwa.md) · [ESP32 terminal](docs/esp-terminal.md)
- [Voice approvals](docs/voice-approvals.md) · [Quiet mode](docs/quiet-mode.md)
- Design: [phase 1](docs/design/phase-1.md), [phase 2](docs/design/phase-2.md), [control](docs/design/nova-control.md), [graphical sessions](docs/design/graphical-sessions.md), [CA rotation](docs/design/ca-rotation.md), [PWA bridge](docs/design/pwa-bridge.md), [PWA pairing](docs/design/pwa-pairing.md). Design documents can contain historical decisions superseded by later work.

## License

Nova is licensed under the [MIT License](LICENSE), except the [wake model](firmware/esp32/components/wake/model/LICENSE), which is CC BY-NC-SA 4.0; see [third-party notices](THIRD_PARTY.md) for material under other terms.

<div align="center">

<img src="docs/assets/brand/rose.png" width="56" alt="" />

<br/>

<h3>Nova is crafted with <a href="https://github.com/Gentleman-Programming/gentle-ai">Gentle-AI</a></h3>

</div>
