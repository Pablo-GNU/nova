use std::{io::Write, process::{Command, Output, Stdio}};

fn run(args: &[&str], input: &str) -> Output {
    run_at(args, input, std::path::Path::new("."))
}
fn run_at(args: &[&str], input: &str, cwd: &std::path::Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova-core"))
        .current_dir(cwd).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let _=child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}
fn ok(output: &Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}
#[test]
fn rejects_uninitialized_state() {
    let temp = tempfile::tempdir().unwrap();
    for command in ["passphrase", "now"] {
        for state in [temp.path().join("missing"), temp.path().to_path_buf()] {
            let output = run(&["backup", command, "--state-dir", state.to_str().unwrap()], "a long password\na long password\n");
            assert_eq!(output.status.code(), Some(1));
            assert_eq!(output.stdout, b"");
            assert_eq!(output.stderr, "Ese directorio no es una instalación de Nova.\n".as_bytes());
            assert!(!temp.path().join("missing").exists());
            assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
        }
    }
}
#[test]
fn backup_round_trip_cli() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let state = state.to_str().unwrap();
    ok(&run(&["init", "--state-dir", state, "--name", "localhost"], ""));
    std::fs::write(std::path::Path::new(state).join("secrets.key"), [7u8; 32]).unwrap();
    rusqlite::Connection::open(std::path::Path::new(state).join("core.db")).unwrap().execute_batch("CREATE TABLE backup_cli_fixture(value TEXT); INSERT INTO backup_cli_fixture VALUES ('saved')").unwrap();
    let pass = "correct horse battery staple";
    let output = run(&["backup", "passphrase", "--state-dir", state], &format!("{pass}\n{pass}\n"));
    assert!(!ok(&output).contains(pass));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(pass));
    let memory = std::path::Path::new(state).join("brain/root/.engram-brain/engram.db");
    std::fs::create_dir_all(memory.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(std::path::Path::new(state).join("core.db"), &memory).unwrap();
    let output = ok(&run(&["backup", "now", "--state-dir", state], ""));
    let listing = ok(&run(&["backup", "list", "--state-dir", state], ""));
    let file = listing.split_whitespace().find(|word| word.ends_with(".novabackup")).unwrap();
    assert!(output.contains(file));
    let managed = std::path::Path::new(state).join("backups").join(file);
    let local = temp.path().join(file);
    std::fs::write(&local, b"corrupt").unwrap();
    let password = format!("{pass}\n");
    let invoke = |args: &[&str]| run_at(args, &password, temp.path());
    let backups = std::path::Path::new(state).join("backups");
    let old_name = format!(".verify-{}", "a".repeat(32));
    let recent_name = format!(".verify-{}", "b".repeat(32));
    let link_name = format!(".verify-{}", "c".repeat(32));
    let similar = format!(".verify-{}z", "d".repeat(32));
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    for name in [&old_name, &recent_name, &similar] { std::fs::create_dir(backups.join(name)).unwrap(); }
    for name in [&old_name, &similar] { std::fs::File::open(backups.join(name)).unwrap().set_modified(old_time).unwrap(); }
    std::os::unix::fs::symlink(backups.join(&similar), backups.join(&link_name)).unwrap();
    let verified = ok(&invoke(&["backup", "verify", file, "--state-dir", state]));
    assert!(!backups.join(&old_name).exists());
    for name in [&recent_name, &similar, &link_name] { assert!(std::fs::symlink_metadata(backups.join(name)).is_ok()); }
    assert!(verified.contains(managed.to_str().unwrap()));
    assert!(verified.contains("Aviso: ") && verified.contains("memoria"));
    assert_eq!(invoke(&["backup", "verify", &format!("./{file}"), "--state-dir", state]).status.code(), Some(1));
    let target = temp.path().join("selected");
    let partial = temp.path().join(format!("selected.partial-{}", "a".repeat(32)));
    let other = temp.path().join(format!("other.partial-{}", "b".repeat(32)));
    std::fs::create_dir(&partial).unwrap(); std::fs::create_dir(&other).unwrap();
    for p in [&partial, &other] { std::fs::File::open(p).unwrap().set_modified(old_time).unwrap(); }
    let restored = ok(&invoke(&["backup", "restore", file, "--state-dir", state, "--to", target.to_str().unwrap()]));
    assert!(!partial.exists()); assert!(other.exists());
    assert!(restored.contains(managed.to_str().unwrap()) && restored.contains("memoria"));
    std::fs::copy(&managed, &local).unwrap();
    std::fs::write(&managed, b"corrupt").unwrap();
    assert_eq!(invoke(&["backup", "verify", file, "--state-dir", state]).status.code(), Some(1));
    assert_eq!(invoke(&["backup", "restore", file, "--state-dir", state, "--to", temp.path().join("rejected").to_str().unwrap()]).status.code(), Some(1));
    assert!(ok(&invoke(&["backup", "verify", file])).contains(local.to_str().unwrap()));
    std::fs::copy(&local, &managed).unwrap();
    let verify = run(&["backup", "verify", file, "--state-dir", state], &format!("{pass}\n"));
    assert!(!ok(&verify).contains(pass));
    let bad = run(&["backup", "verify", file, "--state-dir", state], "wrong\n");
    assert_eq!(bad.status.code(), Some(1));
    assert_eq!(bad.stderr, "Contraseña incorrecta.\n".as_bytes());
    assert!(!String::from_utf8_lossy(&bad.stdout).contains("wrong"));
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("wrong"));
    assert!(backups.join(&recent_name).exists());
    let restored = temp.path().join("restored");
    let target = restored.to_str().unwrap();
    ok(&run(&["backup", "restore", file, "--state-dir", state, "--to", target], &format!("{pass}\n")));
    let db = rusqlite::Connection::open_with_flags(restored.join("core.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let _: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(std::fs::read(restored.join("secrets.key")).unwrap(), std::fs::read(std::path::Path::new(state).join("secrets.key")).unwrap());
    let again = run(&["backup", "restore", file, "--state-dir", state, "--to", target], &format!("{pass}\n"));
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(again.stderr, "El destino ya existe.\n".as_bytes());
    assert_eq!(std::fs::read(restored.join("secrets.key")).unwrap(), [7u8; 32]);
    let missing = run(&["backup", "verify", "missing", "--state-dir", state], &format!("{pass}\n"));
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(missing.stderr, "La copia no está en esta instalación; para un archivo del directorio actual use ./missing.\n".as_bytes());
    assert!(!String::from_utf8_lossy(&missing.stdout).contains(pass));
    assert!(!String::from_utf8_lossy(&missing.stderr).contains(pass));
    let copy=temp.path().join("download.novabackup");
    std::fs::copy(std::path::Path::new(state).join("backups").join(file),&copy).unwrap();
    std::fs::remove_dir_all(state).unwrap();
    let copy=copy.to_str().unwrap();
    ok(&run(&["backup", "verify", copy], &format!("{pass}\n")));
    let detached=temp.path().join("detached");
    ok(&run(&["backup", "restore", copy, "--to", detached.to_str().unwrap()], &format!("{pass}\n")));
    assert_eq!(std::fs::read(detached.join("secrets.key")).unwrap(),[7u8;32]);
    let db=rusqlite::Connection::open_with_flags(detached.join("core.db"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let row:String=db.query_row("SELECT value FROM backup_cli_fixture",[],|r|r.get(0)).unwrap(); assert_eq!(row,"saved");
    #[cfg(unix)] {
        let link=temp.path().join("link"); std::os::unix::fs::symlink(copy,&link).unwrap();
        let rejected=run(&["backup","verify",link.to_str().unwrap()], &format!("{pass}\n"));
        assert_eq!(rejected.status.code(),Some(1));
    }
}

#[cfg(target_os="linux")]
#[test]
fn terminal_no_echo_and_restoration() {
    use std::{fs::File, io::Read, os::fd::{AsRawFd, FromRawFd}};
    fn pty() -> (File, File) {
        let (mut master,mut slave)=(0,0);
        assert_eq!(unsafe { libc::openpty(&mut master,&mut slave,std::ptr::null_mut(),std::ptr::null(),std::ptr::null()) },0);
        assert_eq!(unsafe { libc::fcntl(master,libc::F_SETFD,libc::FD_CLOEXEC) },0);
        unsafe { (File::from_raw_fd(master),File::from_raw_fd(slave)) }
    }
    fn attrs(file:&File) -> libc::termios {
        let mut attrs=std::mem::MaybeUninit::uninit();
        assert_eq!(unsafe {libc::tcgetattr(file.as_raw_fd(),attrs.as_mut_ptr())},0);
        unsafe {attrs.assume_init()}
    }
    fn prompt(stdout:&mut impl Read, expected:&str) {
        let mut bytes=Vec::new(); let mut b=[0];
        while !bytes.ends_with(expected.as_bytes()) { stdout.read_exact(&mut b).unwrap(); bytes.push(b[0]); }
    }
    for mismatch in [false,true] {
        let temp=tempfile::tempdir().unwrap();
        ok(&run(&["init", "--state-dir", temp.path().join("state").to_str().unwrap(), "--name", "localhost"], ""));
        let (mut master,slave)=pty(); let initial=attrs(&slave);
        let mut child=Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["backup","passphrase","--state-dir",temp.path().join("state").to_str().unwrap()])
            .stdin(Stdio::from(slave.try_clone().unwrap())).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut stdout=child.stdout.take().unwrap();
        prompt(&mut stdout,"Contraseña nueva: "); master.write_all(b"secret password\n").unwrap();
        prompt(&mut stdout,"Repita la contraseña: "); master.write_all(if mismatch {b"other password\n"} else {b"secret password\n"}).unwrap();
        let output=child.wait_with_output().unwrap(); assert_eq!(output.status.success(),!mismatch);
        assert_eq!(attrs(&slave).c_lflag,initial.c_lflag);
        let flags=unsafe {libc::fcntl(master.as_raw_fd(),libc::F_GETFL)};
        assert_eq!(unsafe {libc::fcntl(master.as_raw_fd(),libc::F_SETFL,flags|libc::O_NONBLOCK)},0);
        let mut echoed=Vec::new(); let _=master.read_to_end(&mut echoed);
        assert!(!String::from_utf8_lossy(&echoed).contains("password"));
    }
    let temp=tempfile::tempdir().unwrap();
    ok(&run(&["init", "--state-dir", temp.path().join("state").to_str().unwrap(), "--name", "localhost"], ""));
    let (master,slave)=pty();
    let mut child=Command::new(env!("CARGO_BIN_EXE_nova-core")).args(["backup","passphrase","--state-dir",temp.path().join("state").to_str().unwrap()])
        .stdin(Stdio::from(slave)).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    prompt(child.stdout.as_mut().unwrap(),"Contraseña nueva: "); drop(master);
    let output=child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("No se pudo restaurar el terminal."));
}
