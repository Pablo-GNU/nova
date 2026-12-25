use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use nova_pair::{connect, dial, hex, Bundle, Dialed, PairError};
use nova_pki::{Ca, Role};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsConnector;

fn start(mode: &str) -> Result<(Child, String, String, thread::JoinHandle<String>), Box<dyn std::error::Error>> {
    let mut child = Command::new("./build/pair_server").arg(mode)
        .stdout(Stdio::piped()).spawn()?;
    let mut out = BufReader::new(child.stdout.take().ok_or("stdout")?);
    let mut line = String::new();
    if out.read_line(&mut line)? == 0 {
        return Err("server did not start".into());
    }
    let (port, fp) = line.trim_end().split_once('|').ok_or("bad server address")?;
    let endpoint = format!("127.0.0.1:{port}");
    let fp = fp.to_string();
    let reader = thread::spawn(move || {
        let mut rest = String::new();
        out.read_to_string(&mut rest).unwrap();
        rest
    });
    Ok((child, endpoint, fp, reader))
}

fn finish(mut child: Child, reader: thread::JoinHandle<String>) -> String {
    assert!(child.wait().unwrap().success());
    reader.join().unwrap()
}

async fn conversation(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (child, endpoint, fp, reader) = start(mode)?;
    if mode == "bound" {
        match dial(&endpoint, Some(&fp)).await? {
            Dialed::Bound { core_fingerprint } => assert_eq!(core_fingerprint, "core-fingerprint"),
            _ => panic!("expected already bound"),
        }
        assert!(finish(child, reader).contains("result|0\n"));
        return Ok(());
    }
    if mode == "wrong_fp" {
        assert!(connect(&endpoint, Some(&"0".repeat(96))).await.is_err());
        assert!(finish(child, reader).contains("result|-1\n"));
        return Ok(());
    }
    let mut contact = connect(&endpoint, Some(&fp)).await?;
    assert_eq!(contact.hello.fingerprint, fp);
    if mode == "mid_disconnect" {
        drop(contact);
        assert!(finish(child, reader).contains("result|-1\n"));
        return Ok(());
    }
    let csr = contact.fetch_csr().await?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let ca = Ca::generate(now)?;
    let cert = ca.issue_client(&csr, "esp-test", Role::Control, now)?;
    let b = Bundle { node_id: "esp-test".into(), role: "control".into(),
        nonce: if mode == "wrong_nonce" { "wrong".into() } else { contact.hello.nonce.clone() },
        core_addrs: vec!["localhost:1234".into()], ca_cert: hex(ca.cert_der()),
        client_cert: hex(&cert.der) };
    let result = contact.send_bundle(&b.sign(&ca)?).await;
    if mode == "storage" {
        assert!(matches!(result, Err(PairError::Rejected(ref s)) if s == "storage"));
    } else if mode == "wrong_nonce" {
        assert!(matches!(result, Err(PairError::Rejected(_))));
    } else {
        result?;
    }
    let output = finish(child, reader);
    if mode == "success" {
        let expected = format!("commit|esp-test|1|localhost:1234|{}|{}\n", b.ca_cert, b.client_cert);
        assert!(output.contains(&expected));
        assert!(output.contains("result|0\n"));
    } else if mode == "storage" {
        assert!(output.contains("result|-5\n"));
    } else {
        assert!(output.contains("result|-4\n"));
    }
    Ok(())
}

fn raw(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (child, endpoint, _, reader) = start(mode)?;
    let mut stream = TcpStream::connect(endpoint)?;
    if mode == "silent" {
        thread::sleep(Duration::from_millis(1700));
    } else if mode == "garbage" {
        stream.write_all(b"not tls\n")?;
    }
    drop(stream);
    let output = finish(child, reader);
    let code = if mode == "silent" { -2 } else { -1 };
    assert!(output.contains(&format!("result|{code}\n")), "{mode}: {output}");
    Ok(())
}

async fn allocation() -> Result<(), Box<dyn std::error::Error>> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let ca = Ca::generate(now)?;
    for nth in 1.. {
        let (child, endpoint, fp, reader) = start(&format!("allocation:{nth}"))?;
        let mut expected = None;
        if let Ok(mut contact) = connect(&endpoint, Some(&fp)).await {
            if let Ok(csr) = contact.fetch_csr().await {
                let cert = ca.issue_client(&csr, "esp-test", Role::Control, now)?;
                let b = Bundle { node_id: "esp-test".into(), role: "control".into(),
                    nonce: contact.hello.nonce.clone(), core_addrs: vec!["localhost:1234".into()],
                    ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
                let signed = b.sign(&ca)?;
                expected = Some(format!("commit|esp-test|1|localhost:1234|{}|{}\n",
                    b.ca_cert, b.client_cert));
                let _ = contact.send_bundle(&signed).await;
            }
        }
        let output = finish(child, reader);
        let allocation_line = output.lines().find(|line| line.starts_with("allocation|"))
            .ok_or("missing allocation result")?;
        let parts: Vec<_> = allocation_line.split('|').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[3], "0", "allocation {nth} leaked");
        if output.contains("result|0\n") {
            assert!(output.contains(expected.as_deref().ok_or("success without bundle")?));
        }
        if parts[1] == "0" {
            assert!(output.contains("result|0\n"), "allocation {nth}: {output}");
            println!("pair TLS allocation passed: {} failure positions", nth - 1);
            return Ok(());
        }
        assert_eq!(parts[1], "1");
    }
    unreachable!()
}

async fn weak(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (child, endpoint, _, reader) = start(mode)?;
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    if mode == "x25519" {
        provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519];
    }
    let versions: &[&rustls::SupportedProtocolVersion] = if mode == "tls12" {
        &[&rustls::version::TLS12]
    } else {
        &[&rustls::version::TLS13]
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)?
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(endpoint).await?;
    let name = rustls_pki_types::ServerName::try_from("nova-pairing")?;
    assert!(TlsConnector::from(Arc::new(config)).connect(name, tcp).await.is_err());
    let output = finish(child, reader);
    assert!(output.contains("result|-1\n"), "{mode}: {output}");
    Ok(())
}

async fn trickle() -> Result<(), Box<dyn std::error::Error>> {
    let (child, endpoint, fp, reader) = start("trickle")?;
    let cfg = nova_pki::pairing_client_config(Some(fp))?;
    let started = Instant::now();
    let tcp = tokio::net::TcpStream::connect(endpoint).await?;
    let name = rustls_pki_types::ServerName::try_from("nova-pairing")?;
    let stream = TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await?;
    let mut stream = tokio::io::BufReader::new(stream);
    let mut line = String::new();
    assert!(AsyncBufReadExt::read_line(&mut stream, &mut line).await? > 0);
    for _ in 0..3 {
        stream.get_mut().write_all(b"{\"t\":\"csr_request\"}\n").await?;
        line.clear();
        assert!(AsyncBufReadExt::read_line(&mut stream, &mut line).await? > 0);
        tokio::time::sleep(Duration::from_millis(450)).await;
    }
    let (mut read, mut write) = tokio::io::split(stream);
    let writer = tokio::spawn(async move {
        loop {
            if write.write_all(b" ").await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    let mut byte = [0u8; 1];
    let result = tokio::time::timeout(Duration::from_millis(900), read.read(&mut byte)).await;
    assert!(matches!(result, Ok(Ok(0)) | Ok(Err(_))), "trickle did not stop at total deadline");
    assert!(started.elapsed() >= Duration::from_millis(1800));
    writer.abort();
    drop(read);
    let output = finish(child, reader);
    assert!(output.contains("result|-2\n"), "trickle: {output}");
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    for mode in ["success", "wrong_fp", "bound", "storage", "wrong_nonce", "mid_disconnect"] {
        conversation(mode).await?;
    }
    for mode in ["silent", "garbage", "disconnect"] {
        raw(mode)?;
    }
    for mode in ["x25519", "tls12"] {
        weak(mode).await?;
    }
    trickle().await?;
    allocation().await?;
    println!("pair TLS interop passed: 12 scenarios");
    Ok(())
}
