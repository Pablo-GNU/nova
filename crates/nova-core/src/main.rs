#![forbid(unsafe_code)]
mod brain;

use clap::{Parser, Subcommand};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Parser)]
#[command(version, about = "Manage the nova core")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Gestionar copias de seguridad
    #[cfg(unix)]
    #[command(after_help = "Los errores de argumentos muestran el uso estándar y devuelven el código 2.")]
    Backup { #[command(subcommand)] command: nova_core::backup_cli::BackupCommand },
    /// Run an enabled local MCP server in its sandbox
    McpRun {
        /// Initialized core state directory
        #[arg(long)]
        state_dir: PathBuf,
        /// Server identifier
        #[arg(long)]
        server: String,
    },
    /// Manage the private Gentle Shell brain
    Brain {
        /// State directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// setup [--node <path>], status, shell, or arguments forwarded to gentle-shell
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Create the core CA, server identity, and database
    Init {
        /// State directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Server DNS name or IP address (repeatable)
        #[arg(long, required = true)]
        name: Vec<String>,
    },
    /// Manage the existing core server certificate
    Cert {
        #[command(subcommand)]
        command: CertCommand,
    },
    /// Accept approved nodes and track presence
    Serve {
        /// Initialized core state directory
        #[arg(long)]
        state_dir: PathBuf,
        /// TCP addresses in advertised order (repeat or comma-separate; duplicates rejected; first required, others retried)
        #[arg(long, required = true, value_delimiter = ',')]
        listen: Vec<std::net::SocketAddr>,
        /// Private IPv4 address and port; an invalid value disables only the web
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        admin_listen: Option<String>,
        /// Tailscale IPv4 address and port for the PWA
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        pwa_listen: Option<String>,
        /// Tailscale DNS name for the PWA
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        pwa_name: Option<String>,
        /// Built PWA pages directory (or NOVA_PWA_PAGES)
        #[arg(long, value_name = "DIR")]
        pwa_pages: Option<PathBuf>,
        /// Seconds of inactivity before proactive announcements
        #[arg(long, default_value_t = 120)]
        announcement_idle_secs: u64,
    },
}
#[derive(Subcommand)]
enum CertCommand {
    /// Reissue the server leaf with additional DNS/IP names using the existing CA (restart required)
    Reissue {
        /// State directory (default: $XDG_STATE_HOME/nova-core or ~/.local/state/nova-core)
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Additional server DNS name or IP address (repeatable)
        #[arg(long, required = true)]
        name: Vec<String>,
    },
}

fn main() {
    match run() {
        Ok(0) => {},
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

async fn restart_code(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<i32>) -> i32 {
    match receiver.recv().await {
        Some(code) => code,
        None => std::future::pending().await,
    }
}

async fn finish_serve(code: i32, shutdown: impl std::future::Future<Output = ()>) -> i32 {
    shutdown.await;
    code
}
fn pages_warning(enabled: bool, path: Option<&std::path::Path>, error: Option<&str>)
    -> Option<String> {
    let path = path?;
    if !enabled { Some("pwa: pages set but the PWA is off".into()) }
    else { error.map(|error| format!("pwa: cannot use pages {}: {error}", path.display())) }
}

#[cfg(test)]
mod listen_tests {
    use super::*;

    #[test]
    fn pages_warnings_include_disabled_and_load_directory() {
        let path = std::path::Path::new("missing-pages");
        assert_eq!(pages_warning(false, Some(path), None).as_deref(),
            Some("pwa: pages set but the PWA is off"));
        assert_eq!(pages_warning(true, Some(path), Some("bad")).as_deref(),
            Some("pwa: cannot use pages missing-pages: bad"));
        assert_eq!(pages_warning(true, None, None), None);
    }

    #[tokio::test]
    async fn serve_exit_code_follows_orderly_shutdown() {
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = shutdown.clone();
        let code = finish_serve(75, async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }).await;
        assert!(shutdown.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(code, 75);
        assert_eq!(finish_serve(0, async {}).await, 0);
    }

    #[tokio::test]
    async fn closed_restart_channel_does_not_end_serve() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        drop(sender);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20),
            restart_code(&mut receiver)).await.is_err());
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        sender.send(75).unwrap();
        assert_eq!(restart_code(&mut receiver).await, 75);
    }

    #[test]
    fn pwa_flags_and_settings_are_optional_and_validated() {
        let cli = Cli::try_parse_from(["nova-core", "serve", "--state-dir", "state",
            "--listen", "127.0.0.1:7443", "--pwa-listen", "100.64.0.1:8443",
            "--pwa-name", "nova.example.ts.net"]);
        assert!(cli.is_ok());
        use nova_core::daemon::pwa::parse_settings;
        assert!(matches!(parse_settings(None, None), Ok(None)));
        assert!(matches!(parse_settings(Some(""), Some("")), Ok(None)));
        assert!(parse_settings(Some("100.64.0.1:8443"), None).is_err());
        assert!(parse_settings(None, Some("nova.example.ts.net")).is_err());
        assert!(parse_settings(Some("127.0.0.1:8443"), Some("nova.example.ts.net")).is_err());
        assert!(parse_settings(Some("100.64.0.1:8443"), Some("bad.example.com")).is_err());
        assert!(matches!(parse_settings(Some("100.64.0.1:8443"),
            Some("nova.example.ts.net")), Ok(Some(_))));
    }

    #[test]
    fn serve_validates_admin_listen() {
        let parse = |value| Cli::try_parse_from([
            "nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443",
            "--admin-listen", value,
        ]);
        assert!(parse("192.168.50.7:8443").is_ok());
        assert!(parse("127.0.0.1:0").is_ok());
        assert!(parse("100.64.0.1:8443").is_ok());
        assert!(parse("0.0.0.0:8443").is_ok());
        assert!(parse("[::1]:8443").is_ok());
        assert!(Cli::try_parse_from([
            "nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443",
            "--admin-listen",
        ]).is_ok());
    }

    #[test]
    fn serve_accepts_single_and_ordered_multiple_addresses() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Command::Serve { listen, .. } => listen.iter().map(ToString::to_string).collect::<Vec<_>>(),
            _ => panic!("expected serve"),
        };
        assert_eq!(parse(&["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443"]), ["127.0.0.1:7443"]);
        assert_eq!(parse(&["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443,127.0.0.1:7444"]), ["127.0.0.1:7443", "127.0.0.1:7444"]);
        assert_eq!(parse(&["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443", "--listen", "127.0.0.1:7444"]), ["127.0.0.1:7443", "127.0.0.1:7444"]);
        assert!(Cli::try_parse_from(["nova-core", "serve", "--state-dir", "state", "--listen", "127.0.0.1:7443,"]).is_err());
    }
}

fn run_mcp(state: &std::path::Path, id: &str) -> Result<i32, Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    {
        let parent = rustix::process::getppid();
        rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))?;
        if rustix::process::getppid() != parent { return Err("El proceso principal terminó".into()); }
    }
    use nova_core::storage::{bwrap_args, McpStore, Store};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let state = std::fs::canonicalize(state)?;
    let db = Store::open_read_only(state.join("core.db"))?;
    let store = McpStore::new(&db, &state);
    let server = store.get(id)?;
    if !server.enabled || server.kind != "local" { return Err("Servidor MCP no está habilitado o no es local".into()); }
    store.validate_sandbox(&server)?;
    for path in ["/usr", "/bin", "/lib", "/lib64", "/sbin", "/etc/ssl", "/etc/ca-certificates", "/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf", "/etc/passwd", "/etc/group", "/etc/localtime"] {
        if let Ok(path) = std::fs::canonicalize(path) { if state.starts_with(path) { return Err("El estado del core está dentro de una carpeta del sandbox".into()); } }
    }
    let resolved = store.resolved(id)?;
    let parent = state.join("mcp");
    std::fs::create_dir_all(&parent)?;
    if std::fs::symlink_metadata(&parent)?.file_type().is_symlink() || std::fs::canonicalize(&parent)? != parent { return Err("Directorio MCP inválido".into()); }
    let data = parent.join(id);
    std::fs::create_dir_all(&data)?;
    if std::fs::symlink_metadata(&data)?.file_type().is_symlink() || std::fs::canonicalize(&data)? != data { return Err("Directorio MCP inválido".into()); }
    #[cfg(unix)]
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700))?;
    server.validate_binds_for_launch(&state)?;
    let status = std::process::Command::new("/usr/bin/bwrap")
        .args(bwrap_args(&server, &data)?).env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", "/home/mcp").env("LANG", "C.UTF-8")
        .envs(&resolved.env).status();
    let status = match status {
        Ok(status) => status,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => { eprintln!("bwrap no está instalado"); return Ok(125); },
        Err(error) => return Err(error.into()),
    };
    #[cfg(unix)]
    { use std::os::unix::process::ExitStatusExt; Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1))) }
    #[cfg(not(unix))]
    { Ok(status.code().unwrap_or(1)) }
}

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let (state_dir, name) = match Cli::parse().command {
        #[cfg(unix)]
        Command::Backup { command } => { nova_core::backup_cli::run(command)?; return Ok(0); }
        Command::Init { state_dir, name } => (state_dir, name),
        Command::McpRun { state_dir, server } => {
            std::process::exit(run_mcp(&state_dir, &server)?);
        }
        Command::Brain { state_dir, args } => {
            let dir = state_dir
                .or_else(nova_core::daemon::default_state_dir)
                .ok_or("cannot determine state directory; pass --state-dir")?;
            std::process::exit(brain::run(&dir, &args)?);
        }
        Command::Cert { command: CertCommand::Reissue { state_dir, name } } => {
            let dir = state_dir.or_else(nova_core::daemon::default_state_dir)
                .ok_or("cannot determine state directory; pass --state-dir")?;
            let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
            let report = nova_core::daemon::init::reissue_server(&dir, &name, now)?;
            println!("CA fingerprint (SHA-384): {}", report.ca_fingerprint);
            println!("Server names: {}", report.names.join(", "));
            println!("Previous certificate: {}", dir.join("server/server.crt.bak").display());
            println!("Restart nova-core to load the reissued certificate.");
            return Ok(0);
        }
        Command::Serve {
            state_dir,
            listen,
            admin_listen,
            pwa_listen,
            pwa_name,
            pwa_pages,
            announcement_idle_secs,
        } => {
            use nova_core::daemon::web::{AdminConfig, AdminLimits, AdminNet};
            let listen_value = match admin_listen {
                Some(value) => Ok(Some(value)),
                None => match std::env::var("NOVA_ADMIN_LISTEN") {
                    Ok(value) if value.is_empty() => Ok(None),
                    Ok(value) => Ok(Some(value)),
                    Err(std::env::VarError::NotPresent) => Ok(None),
                    Err(_) => Err("dirección de administración no válida"),
                },
            };
            let settings = listen_value.and_then(|value| {
                let Some(value) = value else { return Ok(None) };
                let address = nova_core::daemon::web::parse_listen(&value)
                    .map_err(|_| "dirección de administración no válida")?;
                let net = match std::env::var("NOVA_ADMIN_NET") {
                    Ok(value) => value.parse::<AdminNet>()
                        .map_err(|_| "red de administración no válida")?,
                    Err(std::env::VarError::NotPresent) => AdminNet::for_listen(address),
                    Err(_) => return Err("red de administración no válida"),
                };
                Ok(Some(AdminConfig { listen: address, net, limits: AdminLimits::default() }))
            });
            let (admin, admin_error) = match settings {
                Ok(admin) => (admin, None),
                Err(error) => (None, Some(error)),
            };
            let setting = |flag: Option<String>, variable: &str| -> Result<Option<String>, String> {
                match flag {
                    Some(value) => Ok(Some(value)),
                    None => match std::env::var(variable) {
                        Ok(value) => Ok(Some(value)),
                        Err(std::env::VarError::NotPresent) => Ok(None),
                        Err(_) => Err("invalid PWA setting".into()),
                    },
                }
            };
            let pwa = setting(pwa_listen, "NOVA_PWA_LISTEN").and_then(|listen| {
                setting(pwa_name, "NOVA_PWA_NAME").and_then(|name| {
                    nova_core::daemon::pwa::parse_settings(listen.as_deref(), name.as_deref())
                })
            });
            let path = pwa_pages.or_else(|| std::env::var_os("NOVA_PWA_PAGES")
                .filter(|value| !value.is_empty()).map(PathBuf::from));
            if matches!(&pwa, Ok(None)) {
                if let Some(warning) = pages_warning(false, path.as_deref(), None) {
                    eprintln!("{warning}");
                }
            }
            let pwa = pwa.map(|config| config.map(|config| {
                let Some(path) = path.as_deref() else { return config };
                match nova_core::daemon::pwa::Pages::load(path) {
                    Ok(pages) => config.with_pages(std::sync::Arc::new(pages)),
                    Err(error) => {
                        if let Some(warning) = pages_warning(true, Some(path),
                            Some(&error.to_string())) {
                            eprintln!("{warning}");
                        }
                        config
                    }
                }
            }));
            let code = tokio::runtime::Runtime::new()?.block_on(async {
                let mut server = nova_core::daemon::serve::start_with_pwa(
                    nova_core::daemon::serve::Config { state_dir, listen: listen[0] }, listen,
                    admin, nova_core::daemon::serve::AnnouncementConfig {
                        idle: std::time::Duration::from_secs(announcement_idle_secs),
                    }, admin_error, pwa).await.map_err(|e| e.to_string())?;
                let mut restart = server.take_restart_receiver();
                #[cfg(unix)]
                let code = {
                    let mut term = tokio::signal::unix::signal(
                        tokio::signal::unix::SignalKind::terminate()).map_err(|e| e.to_string())?;
                    tokio::select! {
                        result = tokio::signal::ctrl_c() => { result.map_err(|e| e.to_string())?; 0 },
                        _ = term.recv() => 0,
                        code = restart_code(&mut restart) => code,
                        result = server.finished() => {
                            return Err(format!("server stopped unexpectedly: {result:?}"));
                        }
                    }
                };
                #[cfg(not(unix))]
                let code = tokio::select! {
                    result = tokio::signal::ctrl_c() => { result.map_err(|e| e.to_string())?; 0 },
                    code = restart_code(&mut restart) => code,
                    result = server.finished() => {
                        return Err(format!("server stopped unexpectedly: {result:?}"));
                    }
                };
                let code = finish_serve(code, server.shutdown()).await;
                Ok::<i32, String>(code)
            })?;
            return Ok(code);
        }
    };
    let dir = match state_dir {
        Some(p) => p,
        None => nova_core::daemon::default_state_dir()
            .ok_or("cannot determine state directory; pass --state-dir")?,
    };
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let report = nova_core::daemon::init::init(&dir, &name, now)?;
    println!("CA fingerprint (SHA-384): {}", report.ca_fingerprint);
    println!("Server names: {}", report.names.join(", "));
    Ok(0)
}
