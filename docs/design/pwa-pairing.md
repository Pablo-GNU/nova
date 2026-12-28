# Pairing and session of the PWA

Specs: odd/tasks/pwa.md S2, S4, S6 and decisions D1 to D3. The gateway runs inside core.

## What must hold

1. Only the user can pair a browser: it needs a code that the user reads on a screen that is already trusted.
2. For core a paired browser is one control device, with its own node id and its own certificate. Every check that exists (role, revocation, approvals, audit) applies without an exception for the PWA.
3. The browser never sees the certificate, its key, or a path of the server.
4. A new browser cannot approve. Only `nova approvals allow <id>` on the server changes that; the administration web still cannot.
5. Revoking the device ends its session at once and removes its certificate, its key and its push subscription.

## The code

- Made by `nova pwa code` on the core host or by «Vincular iPhone» on the administration
  devices page. Pairing there does not make the device an approver (admin-web S7).
- 10 characters of the alphabet 23456789ABCDEFGHJKMNPQRSTVWXYZ (49 bits), shown as XXXXX-XXXXX. Compared in constant time; only its hash is in memory; it is lost when core restarts.
- One live code; a new one replaces it. Valid for 10 minutes and for one use. Five wrong tries, counted for all peers together, end it. Then the user makes another one.
- It is typed inside the installed app: iOS does not share the storage of Safari with it.

## Pairing

1. The page sends the code and a name of 1 to 40 printable characters over HTTPS, from the Tailnet, with the right Host and Origin.
2. Core takes the code out before anything else, so that two requests at once cannot both use it.
3. Core makes a new node id (`pwa-` and 8 random hexadecimal characters), a private directory for it, an ML-DSA-87 key and a request, and issues a control certificate through the same function and the same locks that pair any device. Node and certificate are recorded in one transaction; approvals are set to 0 in the same transaction.
4. Core makes the session, and only then answers. If any step fails, everything made in 3 is undone and the user needs a new code.
5. The notice «Nuevo dispositivo vinculado» to other devices is not connected yet.

## The session

- 256 random bits in a cookie `__Host-nova-pwa`: Secure, HttpOnly, SameSite=Strict, Path=/, Max-Age 400 days, renewed at most once a day when it is used. The database keeps only its SHA-256, the node id, and the times of creation and last use.
- One session for each node. 90 days without use end it; the device is then paired again.
- A WebSocket needs the cookie and the exact Origin. Other requests that change something need the Origin too.
- Revocation: the same signal that ends the control session closes the WebSocket; the session row goes in the transaction of the revocation.

## The gateway

- For each open browser: one ControlClient over the loopback connection to the device port with the certificate of that node. It renews its certificate like any client.
- The page calls and gets events; the names are a closed list. Gateway wiring for files and push commands remains open; file identifiers are tokens, not server paths.
- What the gateway sends to the page goes through a bounded queue. Only one window per device is active; a newer connection replaces the previous one.

## Not protected, and accepted

- Whoever holds the unlocked iPhone can use the app and approve, as today with the iPhone app (S4: the user does not want Face ID).
- Another device of the user's own Tailnet can open the page, but without a code it can do nothing.
