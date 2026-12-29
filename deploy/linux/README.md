# Linux desktop control

The client supports X11 desktops without additional build-time system libraries. The X11 server must allow the client user's connection and provide the RandR, XTEST and Shape extensions.

For a Wayland-only session, install `grim` for screenshots and `wtype` for keyboard input; pointer input additionally requires `ydotool` and a working ydotool daemon/device setup. `ydotool` can also provide text entry when `wtype` is unavailable. Availability depends on compositor permissions. Wayland has no purple border overlay; the client logs this limitation. Wayland capture currently treats the combined desktop as display 0.

If the systemd user service does not inherit the graphical environment, optionally run this from the desktop session before starting or restarting the service:

```sh
systemctl --user import-environment DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR
```

The client also attempts systemd environment and local socket discovery. Headless systems report no screen.

## Local Gentle Shell MCP

When the daemon starts, it adds `nova-desktop` to `~/.gentle-shell/agent/mcp.json` if the agent directory exists. Other entries are preserved. An existing entry with custom fields or arguments (including a `user_owned` marker) is left unchanged; an otherwise unchanged entry has its executable path refreshed. Restart Gentle Shell after registration. The configuration starts `nova-client mcp`, which connects to the running daemon through `desktop.sock` in its state directory (mode 0600). If using a non-default state directory, configure that argument manually in the MCP entry.

The caller defaults to `gentle-shell <node-id>`; `nova-client mcp --caller LABEL` overrides it. Use the read-only `desktop_nodes` tool to discover approved node IDs, operating systems and online status before `desktop_open`; the core itself is not a node. Opening desktop access requires human confirmation. `desktop_open` can return a queue ticket and position; pass the ticket to `desktop_wait` instead of requesting another session. Close an active session when finished.
