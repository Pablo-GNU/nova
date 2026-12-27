use std::{path::PathBuf, process::Command, time::Duration};
use nova_core::{brain::BrainEnv, provider_login::{BrainLauncher, Launcher, ProviderLogin, Secret}};

struct FakeLauncher {
    home: PathBuf,
}

impl Launcher for FakeLauncher {
    fn command(&self) -> Result<Command, &'static str> {
        let mut command = Command::new("node");
        command.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/brain/provider-login.mjs"));
        command.env("HOME", &self.home);
        Ok(command)
    }
}

#[cfg(unix)]
#[test]
fn production_launcher_uses_private_home_and_operator_sandbox() {
    let home = tempfile::tempdir().unwrap();
    let wrapper = home.path().join("bwrap");
    std::fs::write(&wrapper, "").unwrap();
    let env = BrainEnv::new(home.path()).with_bwrap(wrapper.clone());
    env.prepare_root().unwrap();
    let launcher = BrainLauncher::new(env.clone(), "/usr/bin/node".into(), None);
    let command = launcher.command().unwrap();
    assert_eq!(command.get_program(), wrapper);
    assert!(command.get_envs().any(|(name, value)| name == "HOME" &&
        value == Some(env.root.as_os_str())));
    assert!(env.root.join("provider-login.mjs").is_file());
    assert!(command.get_args().any(|arg| arg == env.root.join("provider-login.mjs")));
}

#[cfg(unix)]
#[test]
fn dynamic_node_resolution_recovers_after_install() {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = std::env::var_os("NOVA_TEST_DYNAMIC_NODE_DIR") {
        let dir = PathBuf::from(dir);
        let wrapper = dir.join("bwrap");
        std::fs::write(&wrapper, "").unwrap();
        let env = BrainEnv::new(&dir).with_bwrap(wrapper);
        env.prepare_root().unwrap();
        let launcher = BrainLauncher::new_dynamic(env, None);
        assert!(launcher.command().is_err());
        assert!(launcher.command().is_err());
        let node = dir.join("node");
        std::fs::write(&node, "").unwrap();
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(launcher.command().is_ok());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "dynamic_node_resolution_recovers_after_install", "--nocapture"])
        .env("PATH", dir.path())
        .env("NOVA_TEST_DYNAMIC_NODE_DIR", dir.path())
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stderr)
        .matches("provider login: Node unavailable:").count(), 1);
}

#[tokio::test]
async fn provider_login_open_answer_done() {
    let home = tempfile::tempdir().unwrap();
    let package = home.path()
        .join(".gentle-shell/current/node_modules/@earendil-works/pi-coding-agent");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("package.json"),
        r#"{"type":"module","exports":{".":{"import":"./index.js"}}}"#).unwrap();
    std::fs::write(package.join("index.js"), r#"
        export class ModelRuntime {
          static async create() { return new ModelRuntime(); }
          getProviders() { return [{ id: 'maple', name: 'Maple', auth: { oauth: {} } }]; }
          async listCredentials() { return []; }
          async login(provider, method, interaction) {
            interaction.notify({ type: 'auth_url', url: 'https://example.com/login' });
            await interaction.prompt({ type: 'manual_code' });
          }
          async logout() {}
        }
    "#).unwrap();
    let service = ProviderLogin::new(FakeLauncher { home: home.path().to_path_buf() });
    let providers = service.list().await.unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].id, "maple");
    assert!(service.start("desconocido", "oauth", None).await.is_err());
    service.start("maple", "oauth", None).await.unwrap();
    assert_eq!(service.list().await.unwrap()[0].id, "maple");
    let state = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "open" && state.awaiting { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(state.url.as_deref(), Some("https://example.com/login"));
    service.answer(state.id.as_deref().unwrap(), Secret::new("Magnet-private".into()))
        .await.unwrap();
    let done = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "done" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(done.restart_required);
    assert!(!serde_json::to_string(&done).unwrap().contains("Magnet-private"));
    service.logout("maple").await.unwrap();
    assert!(service.state().await.restart_required);
    service.list().await.unwrap();
    assert!(service.state().await.restart_required);
    assert_eq!(service.state().await.state, "done");
    service.acknowledge_restart();
    assert!(!service.state().await.restart_required);
    service.shutdown().await;
}

#[tokio::test]
async fn selecting_login_method_can_lead_to_a_page() {
    let home = tempfile::tempdir().unwrap();
    let package = home.path()
        .join(".gentle-shell/current/node_modules/@earendil-works/pi-coding-agent");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("package.json"),
        r#"{"type":"module","exports":{".":{"import":"./index.js"}}}"#).unwrap();
    std::fs::write(package.join("index.js"), r#"
        export class ModelRuntime {
          static async create() { return new ModelRuntime(); }
          getProviders() { return [{ id: 'maple', name: 'Maple', auth: { oauth: {} } }]; }
          async listCredentials() { return []; }
          async login(provider, method, interaction) {
            await interaction.prompt({ type: 'select',
              options: [{id:'browser',label:'Navegador'}] });
            interaction.notify({ type: 'auth_url', url: 'https://example.com/login' });
            await interaction.prompt({ type: 'manual_code' });
          }
          async logout() {}
        }
    "#).unwrap();
    let service = ProviderLogin::new(FakeLauncher { home: home.path().to_path_buf() });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let choice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "choose" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    service.answer(choice.id.as_deref().unwrap(), Secret::new("browser".into())).await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "failed" || state.state == "open" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(next.state, "open");
    service.cancel().await.unwrap();
    service.shutdown().await;
}

#[tokio::test]
async fn api_key_login_sends_secret_without_exposing_it() {
    let home = tempfile::tempdir().unwrap();
    let package = home.path()
        .join(".gentle-shell/current/node_modules/@earendil-works/pi-coding-agent");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("package.json"),
        r#"{"type":"module","exports":{".":{"import":"./index.js"}}}"#).unwrap();
    std::fs::write(package.join("index.js"), r#"
        export class ModelRuntime {
          static async create() { return new ModelRuntime(); }
          getProviders() { return [{ id: 'maple', name: 'Maple',
            auth: { apiKey: { login() {} } } }]; }
          async listCredentials() { return []; }
          async login(provider, method, interaction) {
            const key = await interaction.prompt({ type: 'secret' });
            if (key !== 'MagnetDistinctiveKey') throw Error(key);
          }
          async logout() {}
        }
    "#).unwrap();
    let service = ProviderLogin::new(FakeLauncher { home: home.path().to_path_buf() });
    service.list().await.unwrap();
    service.start("maple", "api_key", Some(Secret::new("MagnetDistinctiveKey".into())))
        .await.unwrap();
    let state = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "done" || state.state == "failed" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(state.state, "done");
    assert!(!serde_json::to_string(&state).unwrap().contains("MagnetDistinctiveKey"));
    service.shutdown().await;
}

struct ScriptLauncher { mode: &'static str, pid: PathBuf }
impl Launcher for ScriptLauncher {
    fn command(&self) -> Result<Command, &'static str> {
        let mut command = Command::new("node");
        command.args(["-e", r#"
            const fs = require('node:fs');
            const readline = require('node:readline');
            fs.writeFileSync(process.env.PID_FILE, String(process.pid));
            readline.createInterface({input: process.stdin}).on('line', line => {
              const request = JSON.parse(line);
              if (request.command === 'list') {
                const marker = process.env.PID_FILE + '.listed';
                if (process.env.MODE === 'list-fails' && fs.existsSync(marker)) {
                  console.log('{');
                } else {
                  fs.writeFileSync(marker, '');
                  console.log(JSON.stringify({event:'list', providers:[{id:'maple',name:'Maple',
                    oauth:true,api_key:true,connected:false}]}));
                }
              } else if (request.command === 'login') {
                const mode = process.env.MODE;
                if (mode === 'malformed') console.log('{');
                if (mode === 'oversized') console.log('x'.repeat(70000));
                if (mode === 'crash') process.exit(1);
                if (mode === 'http') console.log(JSON.stringify({event:'page',
                  url:'http://evil.test'}));
                if (mode === 'userinfo') console.log(JSON.stringify({event:'page',
                  url:'https://a@evil.test'}));
                if (mode === 'device') console.log(JSON.stringify({event:'device',
                  url:'https://example.com',code:'Magnet!'}));
                if (mode === 'valid-device') console.log(JSON.stringify({event:'device',
                  url:'https://example.com',code:'ABCD-1234'}));
                if (mode === 'unknown') console.log(JSON.stringify({event:'unknown'}));
                if (mode === 'unsupported') console.log(JSON.stringify({
                  event:'failed',kind:'unsupported'}));
                if (mode === 'hang') console.log(JSON.stringify({event:'progress'}));
                if (mode === 'slow-done') {
                  setTimeout(() => console.log(JSON.stringify({event:'done'})), 100);
                }
                if (mode === 'list-fails' || mode === 'unused-key') {
                  console.log(JSON.stringify({event:'done'}));
                }
                if (mode === 'drain') {
                  const child = require('node:child_process').spawn(process.execPath,
                    ['-e', 'setTimeout(() => {}, 4000)'],
                    { detached: true, stdio: ['ignore', 'ignore', 2] });
                  child.unref();
                  fs.writeFileSync(process.env.PID_FILE + '.done', '');
                  console.log(JSON.stringify({event:'done'}));
                }
                if (mode === 'prompt-replace') {
                  console.log(JSON.stringify({event:'page',url:'https://example.com'}));
                  console.log(JSON.stringify({event:'prompt',type:'select',id:'first',
                    options:[{id:'maple',label:'Maple'}]}));
                  setTimeout(() => console.log(JSON.stringify({
                    event:'prompt',type:'text',id:'second'})), 250);
                }
                if (mode === 'withdrawn') {
                  console.log(JSON.stringify({event:'prompt',type:'text',id:'prompt-1'}));
                  setTimeout(() => console.log(JSON.stringify({
                    event:'withdrawn',id:'prompt-1'})), 100);
                }
                if (['leak','echo-text','echo-select'].includes(mode)) {
                  const type = mode === 'leak' ? 'secret' : mode.slice(5);
                  console.log(JSON.stringify({event:'prompt',type,id:'prompt-1',
                    options:type === 'select' ? [{id:'maple-host',label:'Maple'}] : undefined}));
                }
              } else if (request.command === 'answer' &&
                  ['leak','echo-text','echo-select'].includes(process.env.MODE)) {
                console.log(JSON.stringify({event:'page',
                  url:'https://example.com/'+request.value}));
              }
            });
        "#]);
        command.env("MODE", self.mode);
        command.env("PID_FILE", &self.pid);
        Ok(command)
    }
}

async fn failed(service: &ProviderLogin<ScriptLauncher>) -> nova_core::provider_login::State {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "failed" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap()
}

#[tokio::test]
async fn rejects_malformed_oversized_unsafe_and_unknown_events() {
    for (mode, expected) in [("malformed", "invalid"), ("oversized", "invalid"),
        ("http", "invalid"), ("userinfo", "invalid"), ("device", "invalid"),
        ("unknown", "invalid"), ("unsupported", "unsupported"), ("crash", "crash")]
    {
        let temp = tempfile::tempdir().unwrap();
        let service = ProviderLogin::new(ScriptLauncher { mode, pid: temp.path().join("pid") });
        service.list().await.unwrap();
        service.start("maple", "oauth", None).await.unwrap();
        let state = failed(&service).await;
        assert_eq!(state.kind.as_deref(), Some(expected), "{mode}");
        assert_eq!(state.message.as_deref(), Some("No he podido completar la conexión."));
        assert!(!serde_json::to_string(&state).unwrap().contains("Magnet"));
        service.shutdown().await;
    }
}

#[tokio::test]
async fn text_and_select_answers_may_be_reused_in_a_page() {
    for mode in ["echo-text", "echo-select"] {
        let temp = tempfile::tempdir().unwrap();
        let service = ProviderLogin::new(ScriptLauncher { mode, pid: temp.path().join("pid") });
        service.list().await.unwrap();
        service.start("maple", "oauth", None).await.unwrap();
        let prompt = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = service.state().await;
                if state.awaiting { break state; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        service.answer(prompt.id.as_deref().unwrap(), Secret::new("maple-host".into()))
            .await.unwrap();
        let state = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = service.state().await;
                if state.state == "open" || state.state == "failed" { break state; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(state.url.as_deref(), Some("https://example.com/maple-host"));
        assert_eq!(state.state, "open");
        service.shutdown().await;
    }
}

#[tokio::test]
async fn withdrawn_prompt_clears_awaiting_without_failing() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "withdrawn", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let session = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.awaiting { break state.id.unwrap(); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let state = service.state().await;
    assert!(!state.awaiting);
    assert_ne!(state.state, "failed");
    assert!(service.answer(&session, Secret::new("Maple".into())).await.is_err());
    assert_ne!(service.state().await.state, "failed");
    service.shutdown().await;
}

#[tokio::test]
async fn cancellation_before_success_wins() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "slow-done", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    service.cancel().await.unwrap();
    let state = failed(&service).await;
    assert_eq!(state.kind.as_deref(), Some("cancelled"));
    service.shutdown().await;
}

#[tokio::test]
async fn failed_list_preserves_terminal_login_state() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "list-fails", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let before = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "done" { break serde_json::to_string(&state).unwrap(); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(service.list().await.is_err());
    assert_eq!(serde_json::to_string(&service.state().await).unwrap(), before);
    service.shutdown().await;
}

#[tokio::test]
async fn new_prompt_replaces_url_and_choices() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "prompt-replace", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let choose = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "choose" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(choose.url.is_none());
    assert_eq!(choose.options.len(), 1);
    let code = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "code" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(code.url.is_none());
    assert!(code.options.is_empty());
    assert!(code.awaiting);
    service.shutdown().await;
}

#[tokio::test]
async fn done_without_consuming_the_key_fails() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "unused-key", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "api_key", Some(Secret::new("MagnetDistinctive".into())))
        .await.unwrap();
    let state = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "done" || state.state == "failed" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(state.state, "failed");
    assert_eq!(state.kind.as_deref(), Some("invalid"));
    assert!(!serde_json::to_string(&state).unwrap().contains("MagnetDistinctive"));
    service.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn inherited_stderr_does_not_hold_completion() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "drain", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let marker = temp.path().join("pid.done");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !marker.is_file() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let cancel = service.cancel().await;
    let result = tokio::time::timeout(Duration::from_millis(3000), async {
        loop {
            let state = service.state().await;
            if state.state == "done" { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(cancel, Err("stale"));
    assert!(result.is_ok());
    service.shutdown().await;
}

#[tokio::test]
async fn rejects_an_event_echoing_an_answer() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher { mode: "leak", pid: temp.path().join("pid") });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let prompt = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.awaiting { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    service.answer(prompt.id.as_deref().unwrap(), Secret::new("MagnetDistinctive".into()))
        .await.unwrap();
    let state = failed(&service).await;
    assert_eq!(state.kind.as_deref(), Some("invalid"));
    assert!(!serde_json::to_string(&state).unwrap().contains("MagnetDistinctive"));
    service.shutdown().await;
}

#[tokio::test]
async fn device_code_is_available_for_polling() {
    let temp = tempfile::tempdir().unwrap();
    let service = ProviderLogin::new(ScriptLauncher {
        mode: "valid-device", pid: temp.path().join("pid"),
    });
    service.list().await.unwrap();
    service.start("maple", "oauth", None).await.unwrap();
    let state = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = service.state().await;
            if state.state == "device" { break state; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(state.id.is_some());
    assert_eq!(state.user_code.as_deref(), Some("ABCD-1234"));
    assert_eq!(state.url.as_deref(), Some("https://example.com"));
    service.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_and_timeout_reap_the_process_group() {
    for timeout in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let pidfile = temp.path().join("pid");
        let service = ProviderLogin::new(ScriptLauncher { mode: "hang", pid: pidfile.clone() });
        let service = if timeout {
            service.with_timeout(Duration::from_millis(200))
        } else {
            service
        };
        service.list().await.unwrap();
        assert!(service.start("maple", "api_key", Some(Secret::new("!Magnet".into())))
            .await.is_err());
        service.start("maple", "oauth", None).await.unwrap();
        assert!(service.start("maple", "oauth", None).await.is_err());
        let pid = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(value) = std::fs::read_to_string(&pidfile) {
                    if let Ok(pid) = value.parse::<i32>() {
                        if rustix::process::test_kill_process_group(
                            rustix::process::Pid::from_raw(pid).unwrap()).is_ok() { break pid; }
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        if !timeout { service.cancel().await.unwrap(); }
        let state = failed(&service).await;
        assert_eq!(state.kind.as_deref(), Some(if timeout { "timeout" } else { "cancelled" }));
        assert!(rustix::process::test_kill_process_group(
            rustix::process::Pid::from_raw(pid).unwrap()).is_err());
        service.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_and_drop_kill_the_active_process_group() {
    for shutdown in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let pidfile = temp.path().join("pid");
        let service = ProviderLogin::new(ScriptLauncher { mode: "hang", pid: pidfile.clone() });
        service.list().await.unwrap();
        service.start("maple", "oauth", None).await.unwrap();
        let pid = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(value) = std::fs::read_to_string(&pidfile) {
                    if let Ok(pid) = value.parse::<i32>() {
                        if rustix::process::test_kill_process_group(
                            rustix::process::Pid::from_raw(pid).unwrap()).is_ok() { break pid; }
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        if shutdown { service.shutdown().await; }
        drop(service);
        tokio::time::timeout(Duration::from_secs(2), async {
            while rustix::process::test_kill_process_group(
                rustix::process::Pid::from_raw(pid).unwrap()).is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
    }
}
