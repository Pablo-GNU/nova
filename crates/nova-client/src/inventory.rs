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
    let mut output = tempfile::tempfile().ok()?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone().ok()?))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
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
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    output.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    output.take(4096).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

fn env_value(keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "unknown".into())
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

#[cfg(target_os = "linux")]
fn linux_data() -> (String, String, String, u64, Vec<String>) {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        release
            .lines()
            .find_map(|line| {
                line.strip_prefix(key)
                    .map(|value| value.trim_matches('"').to_owned())
            })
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
    (field("NAME="), field("VERSION_ID="), hostname, ram, ips)
}

pub(crate) fn gather() -> InventoryReport {
    #[cfg(target_os = "linux")]
    let (os, os_version, hostname, ram_total_bytes, ips) = linux_data();
    #[cfg(not(target_os = "linux"))]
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
    #[cfg(not(unix))]
    let disk_total_bytes = 0;
    let tools = [
        "git",
        "cargo",
        "python3",
        "node",
        "docker",
        "gentle-shell",
        "gentle-shell-server",
        "pi",
    ]
    .iter()
    .filter_map(|name| {
        probe(name, &["--version"], PROBE_TIMEOUT).map(|version| Tool {
            name: (*name).into(),
            version: Some(version),
        })
    })
    .collect();
    InventoryReport {
        hostname,
        os,
        os_version,
        arch: std::env::consts::ARCH.into(),
        user: env_value(&["USER", "USERNAME"]),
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
