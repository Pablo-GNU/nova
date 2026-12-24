use std::path::Path;
use super::mcp_store::McpServer;

pub fn bwrap_args(server: &McpServer, data_dir: &Path) -> Result<Vec<String>, String> {
    if data_dir.file_name().and_then(|s| s.to_str()) != Some(server.id.as_str()) || data_dir.parent().and_then(Path::file_name).and_then(|s| s.to_str()) != Some("mcp") {
        return Err("Directorio MCP inválido".into());
    }
    let mut args: Vec<String> = vec!["--unshare-all".into()];
    if server.network { args.push("--share-net".into()); }
    args.extend(["--die-with-parent", "--new-session"].map(str::to_string));
    args.extend(system_mounts());
    args.push("--bind".into());
    args.push(data_dir.to_string_lossy().into_owned());
    args.extend(["/home/mcp", "--chdir", "/home/mcp"].map(str::to_string));
    for bind in &server.binds { args.extend([if bind.writable { "--bind" } else { "--ro-bind" }, &bind.path, &bind.path].map(str::to_string)); }
    args.push("--".into());
    args.push(server.command.clone().ok_or("Falta el comando del servidor MCP")?);
    args.extend(server.args.iter().cloned());
    Ok(args)
}

pub(crate) fn system_mounts() -> Vec<String> {
    let mut args: Vec<String> = ["--ro-bind", "/usr", "/usr"].map(str::to_string).into();
    for (path, target) in [("/bin", "usr/bin"), ("/lib", "usr/lib"), ("/lib64", "usr/lib64"), ("/sbin", "usr/sbin")] {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() { args.extend(["--symlink", target, path].map(str::to_string)); }
            else { args.extend(["--ro-bind", path, path].map(str::to_string)); }
        }
    }
    for path in ["/etc/ld.so.cache", "/etc/ssl", "/etc/ca-certificates", "/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf", "/etc/passwd", "/etc/group", "/etc/localtime"] {
        args.extend(["--ro-bind-try", path, path].map(str::to_string));
    }
    args.extend(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"].map(str::to_string));
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Bind, McpServer};
    use std::path::Path;

    fn server(network: bool) -> McpServer {
        McpServer { id: "one".into(), name: "example".into(), kind: "local".into(), description: String::new(), enabled: true, command: Some("/usr/bin/env".into()), args: vec!["arg".into()], url: None, env: vec![], headers: vec![], network, binds: vec![Bind { path: "/opt/example".into(), writable: false }, Bind { path: "/srv/example".into(), writable: true }], created_at: 0, updated_at: 0 }
    }

    #[test]
    fn isolation_network_and_binds() {
        for network in [true, false] {
            let args = bwrap_args(&server(network), Path::new("/state/mcp/one")).unwrap();
            assert_eq!(args.contains(&"--share-net".to_string()), network);
            for flag in ["--unshare-all", "--die-with-parent", "--new-session", "--proc", "--dev", "--tmpfs"] { assert!(args.contains(&flag.to_string())); }
            assert!(args.windows(3).any(|x| x == ["--ro-bind-try", "/etc/ld.so.cache", "/etc/ld.so.cache"]));
            assert!(args.windows(3).any(|x| x == ["--ro-bind", "/opt/example", "/opt/example"]));
            assert!(args.windows(3).any(|x| x == ["--bind", "/srv/example", "/srv/example"]));
            assert!(args.windows(3).any(|x| x == ["--bind", "/state/mcp/one", "/home/mcp"]));
            assert!(!args.iter().any(|x| x == "/state"));
            let split = args.iter().position(|x| x == "--").unwrap();
            assert_eq!(&args[split+1..], ["/usr/bin/env", "arg"]);
        }
    }

    #[test]
    fn rejects_wrong_data_directory() { assert!(bwrap_args(&server(false), Path::new("/state/mcp/other")).is_err()); }

    #[test]
    fn rejects_missing_command() {
        let mut server = server(false);
        server.command = None;
        assert!(bwrap_args(&server, Path::new("/state/mcp/one")).is_err());
    }
}
