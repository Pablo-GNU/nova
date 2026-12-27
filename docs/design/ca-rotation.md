# Client CA trust during rotation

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
