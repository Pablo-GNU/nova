# Client CA trust during rotation

## Core rotation clock safeguards

The 24-hour switch agreement is stored with the successor fingerprint, reason and start time
when the kernel clock is synchronized. A matching agreement can survive a restart; an invalid,
future or different agreement starts a new wait. Unsynchronized checks use only the in-memory
gate. A credible stay decision and a successful synchronized switch clear the stored agreement.
The first periodic check runs within five minutes. Time while core is stopped counts toward the
wait, so a server used only a few hours each day can complete rotation. Time suspended while
core is running is excluded and the adjusted agreement is persisted before later checks, matching
the in-memory gate and keeping the exclusion across a restart.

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
