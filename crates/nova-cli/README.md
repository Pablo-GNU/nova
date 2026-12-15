# nova CLI

## MCP server

Design and safety details: [Phase 2 design](../../docs/design/phase-2.md).

Run `nova mcp` on the core host as its user, optionally with `--state-dir DIR` to select the core state directory. It serves newline-delimited MCP JSON-RPC on stdin/stdout, keeps diagnostics on stderr, and can start even when core is stopped. The read-only tools are `node_list` (approved or pending), `inventory` (optionally refresh), `fs_list`, `fs_stat`, and `fs_read`. Node IDs may include children such as `win-desktop/wsl`. Reads accept a byte offset and a length up to 1 MiB (default 1 MiB), returning UTF-8 text or base64, the returned byte count as `bytes` and `eof`, inferred from a short read. Results are JSON in MCP text content and structured content; operator failures are tool errors.

Mutating tools are disabled by default. `nova mcp --allow-exec` enables `exec` (non-empty `argv`, optional `cwd` and `timeout_secs`, default 60 seconds, maximum 3600); stdout and stderr are each bounded to 256 KiB and `truncated` indicates discarded output. `nova mcp --allow-write` enables `fs_write` (`node`, `path`, `content`, optional `encoding` of `utf-8` or `base64`, and `overwrite`, default false). Writes use chunked transfers. Both tools modify nodes and their dispatches are audited as actor `mcp`.

For a remote MCP client, configure an SSH command, for example:

```json
{"mcpServers":{"nova":{"command":"ssh","args":["server","nova","mcp"]}}}
```

If stdout is closed, nova stops writing and exits silently with status 141. For `exec`, the remote task continues independently after the CLI exits.

`nova [--state-dir DIR] node list [--pending]` lists approved or pending nodes through the local core operator socket. `nova node add <address>` contacts an unpaired client's listener and prints its pending details. Compare its fingerprint with `nova-client fingerprint`, then run `nova node approve <id> --fingerprint <hex> [--role node|control]`. For a relayed child, run `nova node approve <parent>/<child>` without a fingerprint; the parent must already be approved and non-revoked. Approved lists show a PARENT column (`-` for top-level nodes), and pending children show `via <parent>` instead of a fingerprint. Approval prints `approved <id> as <role>`. `nova node revoke <id>` revokes its certificates and disconnects it, printing `revoked <id>`. Approved-node last-seen times are UTC (`YYYY-MM-DD HH:MM:SS`), or `never`. Errors go to stderr with a nonzero exit. The role defaults to the announced app. The default state directory is `$XDG_STATE_HOME/nova-core` when absolute, otherwise `~/.local/state/nova-core`. Run on the core host as its user. Socket reads and writes time out after 30 seconds, except that exec reads have no timeout after the first event. Server-provided table fields and operator error codes and messages have control characters replaced with U+FFFD, and malformed fingerprints display as `<invalid>`. A missing or refused operator socket reports that core is not running; an empty response reports that core closed the connection.

`nova fs stat <node> <path>` shows remote file metadata (kind, size, UTC modification time, octal mode and readonly flag), sanitizing the kind. `nova fs ls <node> <path>` lists a remote directory as KIND, NAME, SIZE and MTIME (UTC `YYYY-MM-DD HH:MM:SS`); control characters in table strings are sanitized. `nova fs cat <node> <path>` writes raw file bytes to stdout without sanitizing terminal control characters; beware of escape sequences when displaying untrusted files. `nova fs put <node> <local-file> <remote-path> [--overwrite]` uploads in 32 KiB chunks, creates by default, and prints `wrote <n> bytes to <node>:<path>` after publication. The node caps transfers at 16 MiB; failed or interrupted transfers expire after 60 seconds. Local read errors identify the local file. Chunked uploads require wire minor 1. Other fs commands are not implemented yet.

`nova inventory <node> [--refresh] [--json]` shows stored inventory; `--refresh` requests a new report from an online node. The default summary shows the UTC update time when known, sanitizes server strings and omits missing fields, while `--json` pretty-prints the raw inventory JSON.

`nova exec <node> [--cwd DIR] [--timeout SECS] [--queue TTL_SECS] -- <argv...>` runs a command and streams its stdout and stderr. Remote output is written as provided by core, **without terminal control-character sanitization**; only run trusted commands and beware of terminal escape sequences. The core decodes output as lossy UTF-8. A queued command reports `queued for <node>` on stderr; opting in to queueing can execute a command more than once. The CLI exits with the remote exit code when it is in 0..=255, 124 on timeout, 130 on cancellation, or 1 on an operator/connection error, missing exit code, or out-of-range remote exit code.
