# Client CA trust during rotation

## Retiring an expired CA

Retirement happens only at core startup, before CA material is loaded. The old CA remains on
disk until the next start so a running core does not need to replace shared CA state. Core starts
retirement only when the successor signed the server certificate and the old CA has expired.
A synchronized, credible running clock records the expired CA fingerprint in `ca.retire.ready`;
on a later start the matching mark allows retirement before clock synchronization. Without the
mark, startup requires synchronization and time not behind the audit or switch-agreement time.
The successor must still have signed the server certificate in either case. The mark is cleared
with the retirement audit record. When retirement is due but waiting, core logs one line beginning
`CA retirement waits: ` with the reason.

A durable marker makes retirement a decision that is resumed on the next start, even if staging
fails. The current and successor pairs remain usable after a staging failure. Recovery locates a
complete successor in `ca/next/`, `ca/promoted/`, `ca/`, or split between the latter two; it
stages, syncs and verifies that pair before destroying current key material. Its key and then
certificate are renamed into `ca/ca.key` and `ca/ca.crt`. The old certificate is retained under
`ca/retired/` when available; its absence is logged. A foreign successor found during cleanup is
preserved there instead of deleted. `ca/promoted/` belongs to core alone; its files may be
replaced or removed during recovery. Recovery refuses foreign current certificates and keys whose
ownership cannot be established, without changing files; read errors leave the marker for retry.
Recognizable interrupted PEM writes and key overwrites remain recoverable.
Core overwrites, syncs and unlinks the old private key. If that key has other hard links,
overwriting changes the data visible through all of them. This is best-effort erasure: SSD wear
leveling, copy-on-write filesystems, snapshots, backups and storage caches can retain copies.
The audit and rotation-record cleanup happen before the marker is removed; a failed write is
retried at the next start. Manual server-certificate reissue is refused while the marker exists.
The previous core version can start after retirement because the current pair remains at the
same paths it already reads.

## Core rotation clock safeguards

The switch agreement stores the successor fingerprint, reason, accumulated proven seconds and
last synchronized wall time. While core runs, matching checks add only monotonic elapsed time;
wall-clock jumps and suspension therefore do not count. A stay or invalid clock ends the agreement.
A failed clear is retried and prevents a new agreement from passing until it succeeds. Writes are
retried without discarding the running process's proven time. A successful switch clears the record;
its audit entry prevents reuse of an old record if clearing failed. Every check that cannot reach
an explicit switch decision, including unreadable CA or server material and storage errors, ends
the agreement and retries clearing if necessary. If the database refuses writes, the process stops,
and the database later recovers, a stale record can remain; switching still requires a current
positive decision.

On restart, time off counts only if the saved record has a synchronized timestamp and the clock is
synchronized at the new check. This lets a server used a few hours a day complete rotation. Between
the last check and process stop, suspension cannot be distinguished from time off and counts.
The first periodic check runs within five minutes.

An unexplained wall-clock jump blocks successor preparation until synchronization returns,
except during the current CA's last 365 days. The preparation wait then starts again. This
sticky preparation safeguard does not change the server certificate switch decision.

The bound CA is always returned, regardless of the local clock. Other authorised CAs are
filtered by their validity at the time of each dial; the unfiltered set remains in memory so a
clock correction can restore them. TLS independently validates certificates at handshake.
An offer signer, including the bound CA, must be valid at the local time.
A readable trust file with an invalid seal permits only the bound CA and forward links signed
from it, both at startup and while running. An unreadable or otherwise unusable file retains the
running identity's last authorised set; startup falls back to the bound CA.
Background trust updates wait briefly for inherited directory locks without blocking the connection.

## Core startup with an unavailable successor

If the successor CA cannot be read, the core starts with only the current CA as a client trust
root and logs the error kind. Periodic checks add the successor once it is readable and valid.
If the server certificate was already switched, clients must trust the successor to authenticate
that server; clients whose own certificates were issued by the successor cannot connect until its
CA material is restored. The core does not infer a trusted client root from the server leaf.
