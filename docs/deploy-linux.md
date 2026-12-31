# Linux deployment

This slice uses **user** units for both daemons, as in design §9. Run core as the homelab operator (e.g. `nova`); the operator socket is private to that UID. Run each client as the desktop user whose files and commands it must access: a client can execute commands and read/write files with all that user's permissions. Only approve trusted cores and clients. The units use fixed `~/.local/state/nova-core` and `~/.local/state/nova-client`, even if `XDG_STATE_HOME` is set; pass `--state-dir` to manual CLI commands when necessary.

The core unit has no systemd filesystem sandbox: user-unit mount sandboxing uses a user namespace, which blocks nested bwrap on Ubuntu with `apparmor_restrict_unprivileged_userns` enabled. This allows bwrap to run Office previews and local MCP sandboxes. The installer creates the core state directory mode 0700; core refuses group/other access and creates `operator.sock` mode 0600, checking that each peer UID matches its own. Do not share that socket or relax the directory permissions. The client intentionally has no filesystem sandbox: it must perform requested operations as its user.

## Homelab core

1. Build the workspace for Linux using your normal build process. Copy the built `nova-core` and `nova` executables into a build directory on the homelab. Set `BIN_DIR` below to that directory. Choose a stable LAN/Tailscale IP or DNS name which clients will use; the server certificate must identify that address. Choose a specific local interface IP, not `0.0.0.0`, and do not forward this port to the internet.
2. As the core user, from this checkout:

   ```sh
   sh deploy/linux/install.sh --core --bin-dir "$BIN_DIR" --name 192.0.2.10
   ```

   This initializes only if `~/.local/state/nova-core/core.db` is absent. If initialization was interrupted, inspect and back up the partial state first; do not remove or overwrite it blindly. The core binary refuses existing partial identity material. To include multiple certificate names, initialize manually with repeated `--name` arguments before installing.
3. Edit `~/.config/nova/core.env`: set `NOVA_LISTEN=192.0.2.10:7443` to the actual local LAN/Tailscale address and port matching the certificate name. The example uses loopback deliberately and is not reachable remotely. Restrict the host firewall to trusted client addresses, allowing inbound TCP 7443 (or the configured port). The installer does not change firewall rules.
   For a board connecting away from home, advertise both addresses in order, for example `NOVA_LISTEN=192.0.2.10:7443,100.64.0.10:7443`; replace both with core's actual addresses. The equivalent `--listen` accepts repeated or comma-separated addresses. Both addresses must be in the server certificate. To add a name to an existing certificate, see [server certificate renewal](#server-certificate-renewal). Pairing or renewal supplies the addresses to the board. Restrict the Tailscale board to the device port with a Tailscale access rule.
4. After editing, enable and start explicitly:

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now nova-core.service
   loginctl enable-linger "$USER"  # may require an administrator
   ```

   Alternatively, rerun the installer with `--enable` **after** editing the env file. Without `--enable` the installer never enables or starts a service. Linger starts the user manager at boot without login; arrange it separately with an administrator.

## Administration web

The web is off by default and is for the home network only. Do not expose or forward its port
on the internet or use a Tailscale address. As the core user:

1. Add `NOVA_ADMIN_LISTEN=192.168.50.10:8443` to `~/.config/nova/core.env`, replacing the
   address with the core's private LAN IPv4 address and the port with an available port.
   The default peer network is the address's /24; set `NOVA_ADMIN_NET` to an IPv4 CIDR if needed.
2. With core running, set the web user and password with `nova web password`. The password is
   read without echo on a terminal and is never passed as a command argument.
3. Restart the user service to load the listener configuration:

   ```sh
   systemctl --user restart nova-core.service
   nova web status
   ```

4. Open the HTTPS address shown by `nova web status` from the home network. The browser will
   warn about the self-signed certificate. Compare its SHA-256 fingerprint with the full
   fingerprint printed by `nova web status` before accepting it.

From the web's Cerebro page, connect or disconnect a provider and follow its sign-in prompts.
Credentials remain in the private brain directory. If the result reports `restart_required`,
restart the brain so it can pick up the changed credentials.

A web-requested restart shuts core down with exit code 75. The systemd unit must use
`Restart=on-failure` or `Restart=always` to start it again. The supplied
`deploy/linux/nova-core.service` uses `Restart=on-failure` and `RestartSec=5s`;
exit code 75 is treated as a failure and triggers that restart.

## PWA

The PWA is off by default. To enable it, set both `NOVA_PWA_LISTEN=100.64.0.1:8443`
(use this machine's Tailscale IPv4 address and an available port) and
`NOVA_PWA_NAME=nova.example.ts.net` (use this machine's actual Tailscale DNS name) in
`~/.config/nova/core.env`, then restart the core service. The equivalent command-line flags are
`--pwa-listen` and `--pwa-name`. Empty settings turn it off; incomplete or invalid settings
disable only the PWA. No PWA port should be forwarded to the internet.

The PWA uses `<state>/pwa` for its certificate and private temporary files. With Tailscale
installed, `sudo tailscale set --operator=<user>` permits the core user to request and renew its
certificate without running core as root. The Tailscale DNS name appears in public
certificate-transparency logs.

## Server certificate renewal

Core automatically renews its server certificate 30 days before expiry without interrupting
existing connections. The previous leaf is kept in `server/server.crt.auto.bak`, rotating the
prior automatic backup. The manual `nova-core cert reissue` command remains useful for adding
names or recovery; stop the daemon first and archive any existing `server/server.crt.bak` before
using it.
The CA rotation is described in the [CA rotation design](design/ca-rotation.md).

## Backups

Backups contain the core database, keys and certificates, settings, brain memory, sessions,
credentials and custom skills, including approved and disabled skills in `brain/skills` and
`brain/skills-disabled`. They exclude `brain/sealed`, received files, reproducible runtime files,
voice models, sockets and locks. The service environment file `~/.config/nova/core.env` and the speech
services are outside the archive; save them separately.

First set a passphrase as the core user. Losing it makes the copies unrecoverable.

```sh
STATE="$HOME/.local/state/nova-core"
nova-core backup passphrase --state-dir "$STATE"
nova-core backup now --state-dir "$STATE"
nova-core backup list --state-dir "$STATE"
nova-core backup verify NAME --state-dir "$STATE"
```

A bare name selects a copy in `--state-dir`, or a file in the current directory when no state directory is given; any argument containing `/` is a path (use `./NAME` for a local file). A downloaded archive can be verified without the old state:

```sh
nova-core backup verify /path/to/copy.novabackup
```

Restore only copies of known origin, because anyone with a copy can make another that opens with the same passphrase.

Stop core before restoring into a new, non-existing directory:

```sh
systemctl --user stop nova-core.service
nova-core backup restore /path/to/copy.novabackup --to "$HOME/.local/state/nova-core-restored"
```

Move the previous state aside, put the restored directory in its place, run
`nova-core brain --state-dir "$STATE" setup`, and start core. Devices paired after the copy
must be paired again.

Automatic copies run daily from 04:00 in the installation's time zone, with up to three attempts; the last seven
days are kept. Nova uses the zone chosen in Ajustes, or that of the default location, or that of the server.
A notice appears if the daily copy fails or after two days without a good copy.

## Speech services (voice)

Spanish is currently the only supported language for replies and speech recognition; Spanish sentences may include English technical terms such as push or deploy.

On the homelab, the optional user services run resident CPU-based faster-whisper speech-to-text and Piper text-to-speech. They listen only on localhost, at TCP ports 10300 and 10200 respectively. Core works without them; voice is unavailable when they are stopped. Replies use one configured Spanish voice; Gentle Shell's `persona.json` changes wording only, not voice selection. An explicit TTS voice overrides the default; an explicit language affects text normalization only.

The pins at the top of `deploy/linux/install-speech.sh` are verified against the homelab install and the immutable voice revision. To update them, set `UV_VERSION`, `WHISPER_PKG_VERSION` and `PIPER_PKG_VERSION` to exact package versions, and `PIPER_VOICES_REV` to an immutable Hugging Face piper-voices commit hash, not a branch or tag. Set `ES_ONNX_SHA256`, `ES_JSON_SHA256`, `EN_ONNX_SHA256` and `EN_JSON_SHA256` to the SHA-256 digests of the respective Spanish and English `.onnx` and `.onnx.json` files from that revision. Verify the source and hashes independently before updating them. Update the revision and all four hashes together when changing voices. The installer refuses to run if any pin is empty or contains `__FILL__` and verifies existing voice files. Missing or mismatched files are downloaded from the pinned revision to a temporary file and replaced only after the download passes verification. A failed download or hash check stops the installer and leaves any existing file untouched; correct the pins or source before retrying.

The tested homelab set also included faster-whisper 1.2.1, piper-tts 1.9.2 and wyoming 1.12.0; these transitive versions are recorded for reference, not enforced by the installer.

As the core user, install the services and models (requires `python3` with `venv` and pip, `curl`, `sha256sum`, network access, and a running systemd user manager):

```sh
sh deploy/linux/install-speech.sh
# To enable and start or restart both services explicitly:
sh deploy/linux/install-speech.sh --enable
```

The installer bootstraps the pinned uv version in `~/.local/share/nova-speech/uv`, uses it to install Python 3.12 and create the speech venv, installs the pinned Wyoming package versions, downloads Spanish and English Piper voices, and pre-downloads the Whisper small model. It prints the installed Wyoming package versions. Package transitive dependencies, Python and the Whisper model are not hash-pinned by this installer. The model downloads and first installation can take time and disk space.

An optional [Parakeet sidecar](../deploy/linux/parakeet.md) can replace Whisper as the configured recognizer without uninstalling it.

On a server shared with other heavy users, increasing the core user's CPU weight halved speech latency under load in measurement. Replace `<uid>` with that user's numeric UID: `sudo systemctl set-property user-<uid>.slice CPUWeight=1000`. Undo with `sudo systemctl revert user-<uid>.slice`; this reverts other configured slice properties too.

The Whisper unit uses `--beam-size 1`: on the homelab, a 2.8 s utterance took ~2.5 s versus ~3.4 s with the default beam size, with the same transcript quality in Spanish and English.

Inspect logs with `journalctl --user -u nova-whisper.service -b` and `journalctl --user -u nova-piper.service -b`. Core only wants these services; their failure does not prevent core from starting.

## Each Linux client

1. As the target desktop user, install the built `nova-client`:

   ```sh
   sh deploy/linux/install.sh --client --bin-dir "$BIN_DIR"
   ```

2. Edit `~/.config/nova/client.env`: set `NOVA_PAIR_LISTEN` to a reachable client LAN IP and fixed port, e.g. `192.0.2.20:7444`. The client defaults to the machine hostname as its node name; optionally set `NOVA_CLIENT_ARGS=--name linux-2` for a unique override. The unit uses standalone `$NOVA_CLIENT_ARGS`, which systemd splits into zero or more arguments; an empty value adds no argument (see `systemd.service(5)`, command lines). The example is loopback-only. Temporarily allow inbound TCP 7444 from the core in the client's firewall. Unpaired listeners can be claimed by any reachable LAN peer; restrict access and complete pairing immediately. Once bound, the listener closes; remove the temporary firewall rule. The client then connects outbound to core's configured TCP port.
3. Start the user unit and optionally enable linger as for core:

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now nova-client.service
   loginctl enable-linger "$USER"  # may require an administrator
   ```

4. On the core host, as its user, add the client and inspect the pending entry:

   ```sh
   ~/.local/bin/nova --state-dir "$HOME/.local/state/nova-core" node add 192.0.2.20:7444
   ~/.local/bin/nova --state-dir "$HOME/.local/state/nova-core" node list --pending
   ```

   On the client, independently obtain `~/.local/bin/nova-client --state-dir "$HOME/.local/state/nova-client" fingerprint`. Compare the complete fingerprint with the pending entry over a trusted channel. Only if they match, on core run:

   ```sh
   ~/.local/bin/nova --state-dir "$HOME/.local/state/nova-core" node approve NODE_ID --fingerprint FINGERPRINT
   ```

   Substitute the displayed ID and compared fingerprint. Client status reports the pinned core fingerprint; compare it to the core fingerprint printed by init (save it securely). The current `nova` CLI has no `core status` command. The service reconnects automatically. The client currently uses manual TCP pairing even on the same host; mDNS and same-host client Unix transport are not implemented.

## Upgrade and uninstall

The brain runs with its program, settings and instructions read-only. After a Gentle Shell update, Nova performs one preparation start before sealing it again. Brain update rollback behavior is provided by the external launcher, not guaranteed by core.

Rebuild and rerun the corresponding installer with the new `--bin-dir`; unchanged files are not recopied, env files are preserved, and an existing `core.db` prevents reinitialization. Reload the user manager if units changed and restart the corresponding unit with `systemctl --user restart nova-core.service` or `nova-client.service`. Restart is manual unless explicitly using `--enable`. Back up state securely before upgrades.

For uninstall, stop and disable the relevant user unit with `systemctl --user disable --now nova-core.service` (or `nova-client.service`), remove that unit from `~/.config/systemd/user/`, run `systemctl --user daemon-reload`, and remove the relevant executables and env file if desired. Keep `~/.local/state/nova-core` and `~/.local/state/nova-client` to retain identities and database. Do not disable linger if other services need it.

## Troubleshooting

Brain model and effort changes apply live after the current reply, without restarting the brain. Core reapplies the persisted choice on each brain start. If reapplication fails, options report `el modelo configurado no se pudo aplicar; usando <provider/model>` using Pi's actual current state; inspect the core journal. Reselect the model to retry or choose another. There is no periodic background retry. Clearing the selection is available while the brain is offline; selecting a non-empty model requires the brain to be running. If an offline clear overlaps another model change, it returns busy and must be retried. If a running brain has no captured startup defaults, clearing only removes the saved choice; Pi's defaults take effect at the next start.

A brain request can return `unavailable` for chat or `offline` for conversation operations. If the message says `brain is starting, try again in a moment`, retry after startup or a restart; repeated failures can be diagnosed in the core journal. If it says `brain keeps failing to start; check the nova-core journal`, repeated startup attempts have failed; inspect the core journal. If it says `brain is not running (run nova-core brain setup)`, the brain launcher is missing: run setup; core detects the launcher automatically.

Use `journalctl --user -u nova-core.service -b` or `journalctl --user -u nova-client.service -b`; check env addresses, certificate names, firewall and `systemctl --user status`. On a client, `nova-client --state-dir "$HOME/.local/state/nova-client" status` reports durable pairing state and fingerprints, not live connectivity. If the listener is unreachable it may already be bound to another core: compare its pinned fingerprint. If recovery is required, review the security consequences before `nova-client reset`; it rotates identity locally and does not revoke the old core certificate. See the client README for recovery. A stopped user manager may need linger or an active login.

For a non-mutating preview use `sh deploy/linux/install.sh --core --bin-dir "$BIN_DIR" --name 192.0.2.10 --dry-run` (or `--client`). The script never deletes state. It installs under the invoking user's HOME only; it does not install system units or require root.
