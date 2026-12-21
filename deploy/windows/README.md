# Windows desktop control

## Local Gentle Shell MCP

On daemon start, if `~/.gentle-shell/agent` exists, nova-client adds `nova-desktop` to `mcp.json`, preserving other entries. Existing entries with custom fields or arguments (including a `user_owned` marker) are not overwritten; an otherwise unchanged entry has its executable path refreshed. Restart Gentle Shell after registration. The entry invokes `nova-client mcp`; use `--caller LABEL` to override the default `gentle-shell <node-id>` caller label. Desktop access requires human confirmation. If `desktop_open` returns a queue ticket, pass it to `desktop_wait`.

**Windows limitation:** local desktop IPC is not yet supported on Windows; the MCP tools cannot currently forward calls there. A per-user Windows IPC implementation and Windows compilation/testing remain necessary.
