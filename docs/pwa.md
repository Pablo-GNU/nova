# Nova on an iPhone

The PWA is Nova's browser-based control, installed on the iPhone's Home Screen. It connects
through Tailscale to the core running on your server; it does not need a separate container.
It is still being completed: push commands and file transfers are not yet connected through
the gateway, and installation and the complete flow have not yet been tested on an iPhone.
Keep the existing iPhone app until you have confirmed the PWA works for you.

## Before you start

Install and connect Tailscale on both the server and the iPhone, on the same tailnet. Enable
MagicDNS and HTTPS certificates for the tailnet. The PWA listens only on a Tailscale IPv4
address; do not forward its port to the internet. Tailscale certificate names appear in public
certificate-transparency logs.

Core needs permission to request and renew its Tailscale certificate. For a user service,
`sudo tailscale set --operator=<user>` grants that user access without running core as root.
See [Linux deployment](deploy-linux.md) for the core service and its environment file.

## Prepare the server

From the repository root, build the pages. The script reads `apps/nova-control/dist` and
writes to `apps/nova-pwa/dist` by default:

```sh
node apps/nova-pwa/build.mjs
```

The pages directory, its included subdirectories and files must be owned by root or the core
user, readable by core, and not writable by group or others. Do not use symbolic links for
the pages directory or its contents. Core loads the pages at startup; restart it after a build.

Set these variables in the core service environment, replacing the invented address, name and
path with your own Tailscale IPv4, MagicDNS name and absolute pages directory:

```sh
NOVA_PWA_LISTEN=100.64.0.10:8444
NOVA_PWA_NAME=nova.example.ts.net
NOVA_PWA_PAGES=/opt/nova/pwa-pages
```

Both the address and name are required. The name must be the server's actual Tailscale name;
the example pages path must point to the output of the build. Restart core after changing the
settings. If the pages cannot be loaded, core logs `pwa: cannot use pages`.

## Install and pair

1. On the iPhone, connect Tailscale and open the server's HTTPS name and PWA port in Safari,
   for example `https://nova.example.ts.net:8444/` with your own name and port.
2. Tap **Compartir**, then **Añadir a pantalla de inicio**. Open Nova from the new icon.
   Pair there: Safari and the installed app do not share their session.
3. On the server, run `nova pwa code`, or use the administration web to request a code.
   Enter it in the installed app, choose a device name and tap **Vincular**. A code is valid
   once for ten minutes; request another if it expires or too many attempts fail.
4. The new device cannot approve requests until you explicitly allow it on the server:
   `nova approvals allow <id>`. The administration web cannot grant approval rights.

To enable notifications, open the installed app's general settings, find **Avisos en este
iPhone**, tap **Activar** and allow notifications when iOS asks. This control is present, but
push subscription commands still need gateway wiring, so notifications are not yet reliable.
Allow microphone access when iOS asks to use voice. iOS chooses the microphone and speaker;
the PWA does not offer a device selector.

## Revoke a device

Use `nova node revoke <id>` on the server. Revocation ends the live connection and removes
the server session and push subscription; the gateway also cleans up the device's private
identity and files. Pair again with a new code to use that device again.

## If something fails

- **Certificate:** check that Tailscale is connected, MagicDNS and HTTPS certificates are
  enabled, the configured name is correct and core may request certificates. Inspect core's
  `pwa:` logs; it retries certificate and listener failures.
- **No notifications:** open the installed app, not Safari; check **Avisos en este iPhone**
  and iPhone Settings › Notifications › Nova. Gateway push wiring is still open.
- **No sound:** check iPhone volume and microphone permission; try the **Escuchar** button
  for the answer. iOS controls the audio devices.
- **«Sin conexión»:** check Tailscale on both devices, that core is running, and the configured
  address, name and port. Reopen the installed app after the connection returns.

Only one window per device can be active: opening another replaces the first. The new-device
notice is not connected yet. Full tests and the real-iPhone installation and test remain open;
the existing app is not removed.
