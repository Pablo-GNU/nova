# Linux desktop control

The client supports X11 desktops without additional build-time system libraries. The X11 server must allow the client user's connection and provide the RandR, XTEST and Shape extensions.

For a Wayland-only session, install `grim` for screenshots and `wtype` for keyboard input; pointer input additionally requires `ydotool` and a working ydotool daemon/device setup. `ydotool` can also provide text entry when `wtype` is unavailable. Availability depends on compositor permissions. Wayland has no purple border overlay; the client logs this limitation. Wayland capture currently treats the combined desktop as display 0.

If the systemd user service does not inherit the graphical environment, optionally run this from the desktop session before starting or restarting the service:

```sh
systemctl --user import-environment DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR
```

The client also attempts systemd environment and local socket discovery. Headless systems report no screen.
