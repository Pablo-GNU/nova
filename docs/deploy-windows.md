# Windows client deployment

The logon task runs as the interactive user, with that user's file and command access; approve only a trusted core. It does not run before login. The Windows client can also relay a WSL sub-client. The explicit state directory below is required on every manual client command: the client's default is different. Windows client key files do not themselves get Unix-style permissions. The installer protects the state directory and existing contents for the current user and SYSTEM before starting the client. Keep backups private and avoid placing state on a filesystem without Windows ACL support.

## Build and install

From WSL, with the Windows GNU target and MinGW installed:

```sh
cargo build --release --target x86_64-pc-windows-gnu -p nova-client
```

Copy `target/x86_64-pc-windows-gnu/release/nova-client.exe` and the `deploy/windows` scripts to the Windows PC. In Windows PowerShell 5.1 as the intended user, substitute the actual binary location:

```powershell
.\install.ps1 -BinPath 'C:\path\to\nova-client.exe' -PairListen '192.0.2.113:7446' -Name 'win-desktop' -DryRun
.\install.ps1 -BinPath 'C:\path\to\nova-client.exe' -PairListen '192.0.2.113:7446' -Name 'win-desktop'
```

The first command only previews; the second copies the executable and creates `nova-client-hidden.vbs` in `$env:LOCALAPPDATA\nova\bin`, and secures `$env:LOCALAPPDATA\nova\state`. Neither registers a task. Inspect the ACL with `icacls "$env:LOCALAPPDATA\nova\state"`. Existing state is retained; reparse points in it are rejected. `-Root` overrides LOCALAPPDATA for isolated testing. Installation fails if ACL hardening or verification fails. Secure any pre-existing copies or backups separately.

## Pair

An unpaired listener can be claimed by a reachable LAN peer. Keep the window short, on a trusted Private network, and do not forward the port to the internet. In an **Administrator** PowerShell on win-desktop, temporarily allow only the homelab:

```powershell
New-NetFirewallRule -DisplayName 'nova-client pairing' -Direction Inbound -Action Allow -Profile Private -Protocol TCP -LocalPort 7446 -Program "$env:LOCALAPPDATA\nova\bin\nova-client.exe" -RemoteAddress 192.0.2.20
```

Use the installed user's actual executable path if the administrator uses a different account. Then, as the intended user, create and start the task:

```powershell
.\install.ps1 -BinPath 'C:\path\to\nova-client.exe' -PairListen '192.0.2.113:7446' -Name 'win-desktop' -Enable
```

On the homelab as the core user:

```sh
nova --state-dir "$HOME/.local/state/nova-core" node add 192.0.2.113:7446
nova --state-dir "$HOME/.local/state/nova-core" node list --pending
```

On win-desktop, independently obtain the full fingerprint:

```powershell
& "$env:LOCALAPPDATA\nova\bin\nova-client.exe" --state-dir "$env:LOCALAPPDATA\nova\state" fingerprint
```

Compare it with the pending fingerprint over a trusted channel. Only if they match, approve the displayed ID on the homelab:

```sh
nova --state-dir "$HOME/.local/state/nova-core" node approve NODE_ID --fingerprint FINGERPRINT
```

Immediately remove the temporary rule in Administrator PowerShell:

```powershell
Remove-NetFirewallRule -DisplayName 'nova-client pairing'
```

The listener closes permanently after binding. Core-to-client operations use the client's outbound connection to core at `192.0.2.20:7443`, not an inbound client rule. Compare the client's pinned core fingerprint with the core's securely recorded fingerprint.

## WSL child

In the selected WSL distro, build or copy the Linux `nova-client` binary, then install it for the WSL user (replace the source path):

```sh
mkdir -p ~/.local/bin
cp /path/to/linux/nova-client ~/.local/bin/nova-client
chmod +x ~/.local/bin/nova-client
```

After pairing the Windows parent, re-run the installer in Windows PowerShell to configure and restart its task:

```powershell
.\install.ps1 -BinPath 'C:\path\to\nova-client.exe' -PairListen '192.0.2.113:7446' -Name 'win-desktop' -WslChild 'wsl' -WslDistro 'Debian' -WslUser 'wsl' -Enable
```

By default the installer queries the selected distro and user with `wsl.exe ... -- printenv HOME`, validates the resulting absolute Linux path, and uses `$HOME/.local/bin/nova-client`; home paths containing spaces are supported. This lookup also runs during `-DryRun`; if it fails, installation stops before changing the launcher. Pass `-WslClientPath` to use an explicit Linux path without querying WSL. The child runs as the specified WSL user from that user's home directory (`wsl.exe --cd ~`), shares the parent's trust, and has no separate certificate or network listener. On the core, inspect pending nodes and approve the child without a fingerprint:

```sh
nova node list --pending
nova node approve win-desktop/wsl
```

Use the actual `<parent>/<child>` name if different. Include the same `-Wsl*` arguments on future installer runs to retain the child configuration; omitting `-WslChild` removes it from the regenerated launcher.

## Status, upgrade, uninstall

```powershell
Get-ScheduledTask -TaskName 'nova-client' | Get-ScheduledTaskInfo
& "$env:LOCALAPPDATA\nova\bin\nova-client.exe" --state-dir "$env:LOCALAPPDATA\nova\state" status
```

The task runs the client hidden through `wscript.exe` and its installed VBScript launcher. The launcher waits for the client and returns its exit code so Task Scheduler can restart it on failure. Status reports durable pairing, not live connectivity. For upgrades, back up state securely, then re-run `install.ps1 -BinPath <new exe> -PairListen <address:port> -Enable` (and the same `-Name`, if used). The installer stops the task and any client running from the installed executable before copying, then updates and starts the task. State is never deleted by install. Without `-Enable`, it still stops the task and client but does not restart them. An isolated `-Root` does not stop or unregister the real task.

Run `.\uninstall.ps1` to remove the task, binary and launcher while retaining state. `.\uninstall.ps1 -PurgeState` also deletes identity and pairing state irreversibly; use only deliberately after backing it up. Remove the firewall rule separately if it remains. Reset rotates the identity locally but does not revoke the old certificate at core; see the client README before recovery.

## Troubleshooting

Check Task Scheduler's **nova-client** task, Last Run Result and History (enable Task Scheduler history if necessary), the user's login session, the Private firewall profile, address and port. To see console diagnostics, stop the task first, then run:

```powershell
& "$env:LOCALAPPDATA\nova\bin\nova-client.exe" --state-dir "$env:LOCALAPPDATA\nova\state" run --pair-listen '192.0.2.113:7446' --name 'win-desktop'
```

Stop the console process before restarting the task: the state lock permits only one client. If already bound, no pairing listener is expected. Check core reachability and server certificate address if outbound connection fails. Inventory on Windows is currently best effort.
