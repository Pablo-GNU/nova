# nova-server — Phase 2 Design: The Brain's Hands

> Status: **implemented and live-checked** · Language: English · Scope: MCP interface; brain hosting is next.

## 1. Summary, goals, non-goals

**Summary.** Phase 2 gives an AI agent one standard interface to inspect and act
on all nodes: MCP is the brain's hands. Phase 1's decision D9 is “Core becomes
an MCP server (phase 2)” — “One interface for any AI agent to control all nodes.”

The user's framing, verbatim:

> “nova-core es el cerebro. nova-control es la aplicacion que habla con nova-core. para que me entiendas, nova-control seria como un teclado, un raton y una pantalla. el cerebro pensante se encuentra en nova-core.”

| Goal | Detail |
|------|--------|
| One interface | Read node status, inventory and files; optionally execute and write. |
| No new listener | Reuse the local operator socket and SSH for remote clients. |
| Safe default | Read-only tools are available; mutations require explicit opt-in. |
| Attribution | MCP-originated dispatches use audit actor `mcp`. |

**Non-goals.** This phase does not implement the brain host, nova-control's
confirmation flow, or a new remotely accessible operator API. The user chose
phase 2, then phase 3, then the Windows app; ESP hardware is not yet available.
See [phase-1.md](phase-1.md) for the foundation.

## 2. Transport and trust boundary

```text
remote MCP client -- ssh <core-host> nova mcp -- stdio MCP
                                                  |
local MCP client -------------- nova mcp ---------+
                                                  |
                                      operator Unix socket -> nova-core -> nodes
```

`nova mcp` is a hand-written JSON-RPC server for MCP **2025-06-18**; it has no
MCP SDK dependency. Messages are newline-delimited on stdin/stdout; diagnostics
belong on stderr. Run it as the core user on the core host. A remote agent uses
`ssh <core-host> nova mcp`; SSH starts the same local command, not a new network
listener. `--state-dir DIR` selects the core state directory.

Security is inherited from the operator socket: mode `0600`, peer uid check,
and a private state directory. Access to that socket grants powerful control
within node-user permissions; SSH access to the core user must be protected.
The server can start while core is stopped, but tool calls need the socket.

## 3. Tool surface

Results are JSON in MCP text content and, on success, `structuredContent`.
Arguments not listed below are rejected. `node` is a node ID and may be a
child ID such as `win-desktop/wsl`; `node_list` itself takes no node ID.

| Tool | Access | Arguments (optional in brackets) | Result | Limits / defaults |
|------|--------|----------------------------------|--------|-------------------|
| `node_list` | Read-only | `[pending]` | `nodes` or `pending` | `pending` defaults to false; true selects pending instead of approved nodes. Omitted arguments are accepted. |
| `inventory` | Read-only | `node`, `[refresh]` | `inventory`, `updated_at` | `refresh` defaults to false. |
| `fs_list` | Read-only | `node`, `path` | `entries` | Directory entries from the node. |
| `fs_stat` | Read-only | `node`, `path` | `stat` | File metadata from the node. |
| `fs_read` | Read-only | `node`, `path`, `[offset, length]` | `content`, `encoding`, `bytes`, `eof` | Offset defaults to 0; length 1–1,048,576 bytes, default 1,048,576. Valid UTF-8 is text; otherwise base64. `eof` is inferred from a short read. |
| `exec` | Mutating | `node`, `argv`, `[cwd, timeout_secs]` | `exit_code`, `timed_out`, `cancelled`, `stdout`, `stderr`, `truncated` | Non-empty string array `argv`; timeout 1–3,600 seconds, default 60. Each output stream is capped at 256 KiB; `truncated` signals discarded output. |
| `fs_write` | Mutating | `node`, `path`, `content`, `[encoding, overwrite]` | `size` (bytes) | Encoding `utf-8` (default) or `base64`; `overwrite` defaults to false (create). Transfers use 32 KiB chunks; the node caps transfers at 16 MiB. |

Read-only tools are always advertised. `exec` and `fs_write` appear in
`tools/list` only when their respective flags are enabled (§4). A command's
nonzero exit code is returned in the `exec` result, not converted into an
operator error. The CLI README describes stdout closure behavior and transfer
details: [nova CLI](../../crates/nova-cli/README.md).

For desktop control, `nova mcp --allow-desktop` and the local `nova-client mcp`
server offer `desktop_steps` after a desktop session is approved. It runs 1–20
steps in order in one call, avoiding round trips, and captures the screen by
default unless `screenshot` is false. Waits are at most 2,000 ms each and
10 seconds total. For example:

```json
{"node":"win-desktop","token":"SESSION_TOKEN","steps":[{"action":"click","x":100,"y":200},{"action":"type","text":"hello"}]}
```

It stops on an action failure or session closure and reports completed and
unrun steps. A launch whose focus could not be verified is a notice; subsequent
only wait steps may follow it; the first other step is not run. No new step
starts after 35 seconds.

## 4. Safety and audit

| Rule | Current behavior / planned change |
|------|-----------------------------------|
| Default | Mutating tools are disabled and hidden from `tools/list`. |
| Explicit opt-in | Start `nova mcp --allow-exec` for `exec`, `--allow-write` for `fs_write`, or use both flags. A direct call to a disabled tool is a tool error. |
| Audit | Every MCP-originated operator dispatch carries actor `mcp`, including reads; mutating dispatches are audited in core with that actor. |
| ND25 | Confirm everything that is not read-only. When nova-control exists, mutating tools go through its confirmation flow instead of these flags. This is planned, not implemented. |

Enabling mutation grants the agent the corresponding power of the target node's
user; an audit trail is not an authorization or confirmation prompt.

## 5. Error model

Operator errors become MCP tool results with `isError: true` and text containing
the operator's verbatim `<code>: <message>`, for example
`offline: node win-desktop is offline`. A missing operator socket reports:

```text
core is not running (no operator socket at <path>)
```

Argument validation, disabled tools and other tool execution failures also
return tool errors. JSON-RPC errors are reserved for protocol problems, such as
invalid JSON, invalid requests, unknown methods or unknown tools. A successful
`exec` tool call can still report a nonzero process exit code.

## 6. Client configuration

Generic MCP stdio configuration for a remote client (SSH must reach the core
user and run non-interactively):

```json
{"mcpServers":{"nova":{"command":"ssh","args":["server","nova","mcp"]}}}
```

To explicitly enable remote execution for that server process:

```json
{"mcpServers":{"nova":{"command":"ssh","args":["server","nova","mcp","--allow-exec"]}}}
```

The future brain hosted on core uses the local form, without SSH:

```json
{"mcpServers":{"nova":{"command":"nova","args":["mcp"]}}}
```

These are generic client configuration shapes; exact file locations and any
client-specific syntax depend on the client.

## 7. Next: brain host

The user's decision, verbatim:

> “con respecto al cerebro. este va en nova-core, debe usar una instancia de gentle-shell en rpc y mandarle ordenes. ese gentle-shell debe estar autoalojado en nova-core y podra ser actualizado y configurado desde nova-core.”

The planned brain host has nova-core supervise its own gentle-shell installation
under its state directory as a child in RPC mode (`gentle-shell --mode rpc`),
send orders and read events over JSONL stdio. Its tools use local `nova mcp`,
without SSH; core provides install, update and configuration commands for that
instance. This is a subsequent work package, not a feature delivered here.

| Open item | Verify before implementation |
|-----------|------------------------------|
| RPC | Exact JSONL protocol, commands and events. |
| Lifecycle | Installation and update method. |
| Configuration | File locations and configuration of version, model/provider and MCP. |

## 8. Live verification

Recorded in [phase-2 task log](../../odd/tasks/phase-2.md):

| Check | Observed result |
|-------|-----------------|
| `ssh server nova mcp` | Initialize succeeded; read-only `tools/list` returned `node_list`, `inventory`, `fs_list`, `fs_stat`, `fs_read`. |
| Node and filesystem reads | `node_list` returned four nodes; `fs_stat` on `win-desktop/wsl` `/home/wsl` returned a directory; `fs_read` on `linux-1` `/etc/hostname` returned UTF-8. |
| Inventory and error | `inventory` on `win-desktop` with refresh succeeded; unknown node returned `isError` with `not_found: node not found: nope`. |
| `ssh server nova mcp --allow-exec` | `exec` appeared in the tool list; `fs_write` remained hidden without `--allow-write`. `node_list` without arguments succeeded. |
| Execution | `win-desktop/wsl` produced `hola desde workstation` and exit code 3; `win-desktop` running `cmd /c ver` returned the Windows version with correct accents. |

These are recorded live observations, not a claim that every tool or failure
mode was exercised live.
