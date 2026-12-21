//! Linux graphical session discovery helpers.
use std::{fs, os::unix::fs::FileTypeExt, path::Path};

#[derive(Debug, Default, PartialEq, Eq)]
struct SessionEnv {
    display: Option<String>,
    wayland_display: Option<String>,
    runtime_dir: Option<String>,
}

fn parse_systemd_environment(output: &str) -> SessionEnv {
    let mut env = SessionEnv::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = (!value.is_empty()).then(|| value.to_owned());
        match key {
            "DISPLAY" => env.display = value,
            "WAYLAND_DISPLAY" => env.wayland_display = value,
            "XDG_RUNTIME_DIR" => env.runtime_dir = value,
            _ => {}
        }
    }
    env
}

fn scan_sockets(runtime: &Path, x11: &Path) -> SessionEnv {
    fn first_socket(dir: &Path, valid: impl Fn(&str) -> bool) -> Option<String> {
        let mut names: Vec<_> = fs::read_dir(dir).ok()?.filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_socket() { return None; }
            let name = entry.file_name().into_string().ok()?;
            valid(&name).then_some(name)
        }).collect();
        names.sort();
        names.into_iter().next()
    }
    SessionEnv {
        wayland_display: first_socket(runtime, |name| name.strip_prefix("wayland-").is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))),
        display: first_socket(x11, |name| name.strip_prefix('X').is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))).map(|name| format!(":{}", &name[1..])),
        runtime_dir: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::net::UnixListener};

    #[test]
    fn systemd_environment_only_extracts_nonempty_display_values() {
        let env = parse_systemd_environment("DISPLAY=:2\nWAYLAND_DISPLAY=wayland-0\nOTHER=ignored\nXDG_RUNTIME_DIR=/run/user/1000\n");
        assert_eq!(env.display.as_deref(), Some(":2"));
        assert_eq!(env.wayland_display.as_deref(), Some("wayland-0"));
        assert_eq!(env.runtime_dir.as_deref(), Some("/run/user/1000"));
        assert_eq!(parse_systemd_environment("DISPLAY=\nWAYLAND_DISPLAY=\n").display, None);
        assert_eq!(parse_systemd_environment("DISPLAY=\nWAYLAND_DISPLAY=\n").wayland_display, None);
    }

    #[test]
    fn scans_only_graphical_unix_sockets_in_sorted_order() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("runtime");
        let x11 = dir.path().join("x11");
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&x11).unwrap();
        let _wayland = UnixListener::bind(runtime.join("wayland-2")).unwrap();
        let _wayland_first = UnixListener::bind(runtime.join("wayland-0")).unwrap();
        let _x11 = UnixListener::bind(x11.join("X12")).unwrap();
        fs::write(runtime.join("wayland-1"), "not a socket").unwrap();
        fs::write(x11.join("X0"), "not a socket").unwrap();
        let found = scan_sockets(&runtime, &x11);
        assert_eq!(found.wayland_display.as_deref(), Some("wayland-0"));
        assert_eq!(found.display.as_deref(), Some(":12"));
        assert_eq!(scan_sockets(&dir.path().join("missing"), &dir.path().join("missing")), SessionEnv::default());
    }
}
