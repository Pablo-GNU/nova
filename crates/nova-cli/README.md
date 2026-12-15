# nova CLI

`nova [--state-dir DIR] node list [--pending]` lists approved or pending nodes through the local core operator socket. The default state directory is `$XDG_STATE_HOME/nova-core` when absolute, otherwise `~/.local/state/nova-core`. Run on the core host as its user.
