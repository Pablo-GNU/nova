use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use std::{
    fs,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use webpki::{aws_lc_rs::ML_DSA_87, EndEntityCert, KeyUsage};

#[test]
fn init_creates_valid_identity_and_refuses_repeat() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_nova-core"))
            .args(["init", "--state-dir"])
            .arg(&dir)
            .args(["--name", "example.test", "--name", "127.0.0.1"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("example.test") && stdout.contains("127.0.0.1"));
    let files = [
        "ca/ca.crt",
        "ca/ca.key",
        "server/server.crt",
        "server/server.key",
        "core.db",
    ];
    let contents: Vec<_> = files
        .iter()
        .map(|p| fs::read(dir.join(p)).unwrap())
        .collect();
    let ca = CertificateDer::from(pem::parse(&contents[0]).unwrap().into_contents());
    let cert = CertificateDer::from(pem::parse(&contents[2]).unwrap().into_contents());
    assert!(stdout.contains(&nova_pki::sha384_hex(ca.as_ref())));
    let anchor = webpki::anchor_from_trusted_cert(&ca).unwrap();
    let ee = EndEntityCert::try_from(&cert).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    ee.verify_for_usage(
        &[ML_DSA_87],
        &[anchor],
        &[],
        UnixTime::since_unix_epoch(now),
        KeyUsage::server_auth(),
        None,
        None,
    )
    .unwrap();
    for name in ["example.test", "127.0.0.1"] {
        ee.verify_is_valid_for_subject_name(&ServerName::try_from(name).unwrap())
            .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for p in ["ca/ca.key", "server/server.key", "core.db"] {
            assert_eq!(
                fs::metadata(dir.join(p)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let second = run();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already"));
    for (p, before) in files.iter().zip(contents) {
        assert_eq!(fs::read(dir.join(p)).unwrap(), before);
    }
}

#[test]
fn help_lists_init() {
    let output = Command::new(env!("CARGO_BIN_EXE_nova-core"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout).unwrap().contains("init"));
}
