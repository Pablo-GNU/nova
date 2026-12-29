# Windows desktop control

## Local Gentle Shell MCP

On daemon start, if `~/.gentle-shell/agent` exists, nova-client adds `nova-desktop` to `mcp.json`, preserving other entries. Existing entries with custom fields or arguments (including a `user_owned` marker) are not overwritten; an otherwise unchanged entry has its executable path refreshed. Restart Gentle Shell after registration. The entry invokes `nova-client mcp`; use `--caller LABEL` to override the default `gentle-shell <node-id>` caller label. Use the read-only `desktop_nodes` tool to discover approved node IDs, operating systems and online status before `desktop_open`; the core itself is not a node. Opening desktop access requires human confirmation. If `desktop_open` returns a queue ticket, pass it to `desktop_wait`.

The local MCP connects to `\\\\.\\pipe\\nova-desktop-<username>`. The pipe rejects remote clients and grants access only to the current user's SID. Windows compilation and the ignored live named-pipe test must be run on Windows. The daemon must be running under the same user as Gentle Shell.
