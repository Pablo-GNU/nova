use nova_proto::{InventoryReport, Tool};
use std::{
    io::{Read, Seek, SeekFrom},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

// A temporary file avoids pipe-buffer deadlocks and descendants holding a pipe open.
fn probe(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let output = probe_output(program, args, timeout)?;
    let line = output.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

fn probe_output(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut output = tempfile::tempfile().ok()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone().ok()?))
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                break;
            }
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(10)),
            _ => {
                #[cfg(unix)]
                if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
                    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    output.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    output.take(65536).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn env_value(keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

/// Returns the current user, using the platform's conventional environment variable.
pub fn user() -> String {
    #[cfg(windows)]
    {
        env_value(&["USERNAME"])
    }
    #[cfg(not(windows))]
    {
        env_value(&["USER", "USERNAME"])
    }
}

#[cfg(any(windows, test))]
fn windows_version(output: &str) -> Option<String> {
    let value = |key: &str| {
        output.lines().find_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix(key)?.trim_start();
            let rest = rest.strip_prefix("REG_SZ")?.trim();
            (!rest.is_empty()).then_some(rest)
        })
    };
    let product = value("ProductName")?;
    let display = value("DisplayVersion")?;
    let build = value("CurrentBuild")?;
    let build_number = build.parse::<u32>().ok()?;
    let product = if build_number >= 22000 {
        product.replacen("Windows 10", "Windows 11", 1)
    } else {
        product.to_owned()
    };
    Some(format!("{product} {display} (build {build})"))
}

#[cfg(any(windows, test))]
fn windows_number(output: &str) -> Option<u64> {
    output.trim().parse().ok()
}

#[cfg(any(windows, test))]
fn windows_ips(output: &str) -> Vec<String> {
    output
        .split_whitespace()
        .filter_map(|s| s.parse::<std::net::IpAddr>().ok())
        .filter(|ip| match ip {
            std::net::IpAddr::V4(ip) => !ip.is_loopback() && !ip.is_link_local(),
            std::net::IpAddr::V6(ip) => !ip.is_loopback() && !ip.is_unicast_link_local(),
        })
        .map(|ip| ip.to_string())
        .collect()
}

#[cfg(windows)]
fn powershell(script: &str) -> Option<String> {
    probe_output(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
        Duration::from_secs(5),
    )
}

/// Returns the system hostname when available and non-empty.
pub fn hostname() -> Option<String> {
    #[cfg(unix)]
    let name = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    #[cfg(not(unix))]
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    (!name.trim().is_empty()).then_some(name)
}

#[cfg(any(target_os = "linux", test))]
fn release_field(release: &str, key: &str) -> Option<String> {
    let value = release
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))?;
    let mut chars = value.chars().peekable();
    let quote = match chars.peek() {
        Some('\'' | '"') => chars.next(),
        _ => None,
    };
    let mut result = String::new();
    while let Some(c) = chars.next() {
        if Some(c) == quote {
            return chars.peek().is_none().then_some(result);
        }
        if c == '\\' && quote != Some('\'') {
            let next = chars.next()?;
            if quote == Some('"') && !matches!(next, '$' | '`' | '"' | '\\') {
                result.push('\\');
            }
            result.push(next);
        } else {
            result.push(c);
        }
    }
    quote.is_none().then_some(result)
}

#[cfg(target_os = "linux")]
fn linux_data() -> (String, String, String, u64, Vec<String>) {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        release_field(&release, key)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".into())
    };
    let hostname = hostname().unwrap_or_else(|| "unknown".into());
    let ram = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        })
        .unwrap_or(0)
        .saturating_mul(1024);
    let ips = probe("hostname", &["-I"], PROBE_TIMEOUT)
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|s| s.parse::<std::net::IpAddr>().ok())
        .map(|ip| ip.to_string())
        .collect();
    (field("NAME"), field("VERSION_ID"), hostname, ram, ips)
}

fn probe_tools(names: &[&str]) -> Vec<Tool> {
    thread::scope(|scope| {
        names
            .iter()
            .map(|&name| {
                scope.spawn(move || {
                    probe(name, &["--version"], PROBE_TIMEOUT).map(|version| Tool {
                        name: name.into(),
                        version: Some(version),
                    })
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|handle| handle.join().ok().flatten())
            .collect()
    })
}

pub(crate) fn gather() -> InventoryReport {
    #[cfg(target_os = "linux")]
    let (os, os_version, hostname, ram_total_bytes, ips) = linux_data();
    #[cfg(windows)]
    let (os, os_version, hostname, ram_total_bytes, ips) = (
        "windows".to_owned(),
        probe_output(
            "reg.exe",
            &[
                "query",
                r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            ],
            Duration::from_secs(5),
        )
        .and_then(|s| windows_version(&s))
        .unwrap_or_else(|| "unknown".into()),
        hostname().unwrap_or_else(|| "unknown".into()),
        powershell("(Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).TotalPhysicalMemory")
            .and_then(|s| windows_number(&s))
            .unwrap_or(0),
        powershell("Get-NetIPAddress -ErrorAction Stop | Select-Object -ExpandProperty IPAddress")
            .map(|s| windows_ips(&s))
            .unwrap_or_default(),
    );
    #[cfg(not(any(target_os = "linux", windows)))]
    let (os, os_version, hostname, ram_total_bytes, ips) = (
        std::env::consts::OS.to_owned(),
        "unknown".to_owned(),
        hostname().unwrap_or_else(|| "unknown".into()),
        0,
        Vec::new(),
    );
    #[cfg(unix)]
    let disk_total_bytes = rustix::fs::statvfs("/")
        .map(|s| s.f_blocks.saturating_mul(s.f_frsize))
        .unwrap_or(0);
    #[cfg(windows)]
    let disk_total_bytes = powershell("(Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='$env:SystemDrive'\" -ErrorAction Stop).Size")
        .and_then(|s| windows_number(&s)).unwrap_or(0);
    #[cfg(not(any(unix, windows)))]
    let disk_total_bytes = 0;
    let tools = probe_tools(&[
        "git",
        "cargo",
        "python3",
        "node",
        "docker",
        "gentle-shell",
        "gentle-shell-server",
        "pi",
    ]);
    InventoryReport {
        hostname,
        os,
        os_version,
        arch: std::env::consts::ARCH.into(),
        user: user(),
        cpu_cores: std::thread::available_parallelism()
            .map(|n| n.get().min(u32::MAX as usize) as u32)
            .unwrap_or(1),
        ram_total_bytes,
        disk_total_bytes,
        ips,
        tools,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn tool_probes_run_concurrently() {
        tokio::time::timeout(
            Duration::from_secs(20),
            tokio::task::spawn_blocking(|| {
                use std::os::unix::fs::PermissionsExt;
                let dir = tempfile::tempdir().unwrap();
                let script = dir.path().join("slow");
                std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
                let name = script.to_str().unwrap();
                let start = Instant::now();
                assert!(probe_tools(&[name; 8]).is_empty());
                assert!(start.elapsed() < Duration::from_secs(2));
            }),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timed_out_probe_kills_descendant_group() {
        tokio::time::timeout(
            Duration::from_secs(20),
            tokio::task::spawn_blocking(|| {
                let dir = tempfile::tempdir().unwrap();
                let pidfile = dir.path().join("pid");
                let script = format!("sleep 30 & echo $! > '{}'; wait", pidfile.display());
                assert_eq!(
                    probe("sh", &["-c", &script], Duration::from_millis(300)),
                    None
                );
                let pid: i32 = std::fs::read_to_string(pidfile)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                let pid = rustix::process::Pid::from_raw(pid).unwrap();
                for _ in 0..100 {
                    let state = std::fs::read_to_string(format!("/proc/{}/stat", pid.as_raw_pid()));
                    if state.is_err() || state.unwrap().split_whitespace().nth(2) == Some("Z") {
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                panic!("descendant remains alive");
            }),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[test]
    fn os_release_quoting() {
        let release = "PRETTY_NAME=\"A \\\"quoted\\\" \\$name\"\nNAME='Single \\\\ literal'\nVERSION_ID=one\\ two\n";
        assert_eq!(
            release_field(release, "PRETTY_NAME").as_deref(),
            Some("A \"quoted\" $name")
        );
        assert_eq!(
            release_field(release, "NAME").as_deref(),
            Some("Single \\\\ literal")
        );
        assert_eq!(
            release_field(release, "VERSION_ID").as_deref(),
            Some("one two")
        );
        assert_eq!(release_field("NAME=\"unterminated", "NAME"), None);
        assert_eq!(
            release_field("NAME=\"a\\qb\"", "NAME").as_deref(),
            Some("a\\qb")
        );
    }

    #[test]
    fn windows_registry_and_numbers() {
        let registry = "\r\nHKEY_LOCAL_MACHINE\\...\r\n    ProductName    REG_SZ    Windows 10 Pro\r\n    DisplayVersion    REG_SZ    25H2\r\n    CurrentBuild    REG_SZ    26300\r\n";
        assert_eq!(
            windows_version(registry),
            Some("Windows 11 Pro 25H2 (build 26300)".into())
        );
        assert_eq!(
            windows_version(&registry.replace("26300", "21999")),
            Some("Windows 10 Pro 25H2 (build 21999)".into())
        );
        assert_eq!(windows_version("bad"), None);
        assert_eq!(windows_number("  123456\r\n"), Some(123456));
        assert_eq!(windows_number("not a number"), None);
        assert_eq!(
            windows_ips("127.0.0.1\n169.254.1.1\n192.0.2.2\n::1\nfe80::1\n2001:db8::1\ninvalid"),
            vec!["192.0.2.2", "2001:db8::1"]
        );
    }

    #[tokio::test]
    async fn missing_and_hanging_probes_are_omitted() {
        tokio::time::timeout(
            Duration::from_secs(20),
            tokio::task::spawn_blocking(|| {
                assert_eq!(
                    probe(
                        "nova-nonexistent-inventory-tool-922a",
                        &["--version"],
                        PROBE_TIMEOUT
                    ),
                    None
                );
                #[cfg(unix)]
                assert_eq!(probe("sleep", &["5"], Duration::from_millis(100)), None);
            }),
        )
        .await
        .unwrap()
        .unwrap();
    }
}
