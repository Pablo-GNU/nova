# Graphical sessions

On Linux, the client discovers a usable display from its environment, the user systemd manager,
or same-user processes. It checks for changes every 10 seconds and retries on desktop open when
no screen is known. A lost display ends local desktop control and releases input; the client
announces changed screen capabilities through a fresh hello on a clean reconnect when the node is
idle. Running commands, file transfers, queued dispatches, desktop control, an agent session
operation, or a connected child defer this reconnect. An open agent session alone does not defer it;
if only a session operation holds the bridge, the reconnect proceeds after one minute. A connected child defers it until the next ordinary
connection. The core records the disconnect and online transitions immediately, without creating
an offline attention item. A disconnect ends active desktop control with the audit reason
`disconnected`, but preserves waiting requests and the 30-minute permission. If the next hello
reports no screen after a screen was previously present, that node's permissions are withdrawn;
reconnecting with a screen preserves them. A hello reports the debounced state: one failed probe
is not a loss, because core withdraws the user's 30-minute permission when a screen disappears.
Before a dial round, an idle desktop is refreshed for at most three seconds. Emergency stop still
withdraws permissions. The same
disconnect behavior applies to Windows and macOS, which do not perform Linux display refreshes.
Older cores may retain an old control session until it is closed or expires. An idle headless
Linux node runs a bounded systemd query and scans at most 512 same-user process environments per
10-second tick. When no discovered display is available, it also tries up to 16 same-user X11
sockets, newest first, using `$HOME/.Xauthority`. Remote and forwarded DISPLAY values from the
manager and processes are ignored: a forwarded display belongs to another computer, and Nova
would control the wrong machine. A bare `:N`, including the client's own, uses only the Unix
socket: TCP fallback could reach a forwarded session or another user's server. Only the client's
own explicit host DISPLAY can use TCP. The client's explicit DISPLAY relies on X11 authorization,
while Unix peers for discovered displays must be owned by root or the client user.

If the client's environment supplies a local `DISPLAY` but not `WAYLAND_DISPLAY`, the user
manager's Wayland display is inherited only when its local `DISPLAY` identifies the same display
and screen and the runtime directories do not conflict. Existing client Wayland settings are
preserved. Missing or different manager displays, remote or forwarded displays, and conflicting
runtime directories do not establish the same session and are not combined.

When a lost X11 connection leaves key, modifier, or button releases unconfirmed, the client retains
those releases with the retired backend and retries them on later refreshes, even if discovery
finds no display. It retries only the same endpoint, before reusing that endpoint for control. If
both old and new Unix peer PIDs are known and differ, the server has restarted and the old releases
are discarded; if either PID is unavailable, including for TCP, the client retries on the same
endpoint. Consequently, an unidentifiable replacement server at that endpoint could receive an old
release. Successful releases and individual ordinary request errors are forgotten; connection
failures retain the remaining releases. No presses are replayed. A client close makes one final
bounded attempt.

Pending releases expire after five minutes or 30 retry attempts, whichever comes first, with one log
line per expired backend. Expiry is enforced on refresh or close, and no retry is started after the
limit. An endpoint whose releases expire during a refresh is not reused until a later refresh.
