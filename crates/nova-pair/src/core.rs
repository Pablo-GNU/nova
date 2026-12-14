//! Core's side of the wire exchange (§4.2 steps 3, 5, 6). Used by nova-core's `pairing` module.

use std::sync::Arc;

use nova_pki::{cert_spki_fingerprint, csr_fingerprint, pairing_client_config};
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::{client::TlsStream, TlsConnector};

use crate::wire::{hex, unhex, Chan, Hello, Msg, SignedBundle, STEP_TIMEOUT};
use crate::PairError;

/// An open pairing session with one unpaired client. Dropping it ends the session.
pub struct Contact {
    ch: Chan<TlsStream<TcpStream>>,
    /// What the client announced, already checked against its TLS key.
    pub hello: Hello,
}

/// What a Bound client answers instead of a session (§4.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundInfo {
    /// SHA-384 of the CA certificate the client is pinned to.
    pub core_fingerprint: String,
    /// The client certificate it holds (DER). Not proof of anything until the core that claims to
    /// have issued it verifies it against its own CA.
    pub cert: Vec<u8>,
}

/// Outcome of [`dial`].
pub enum Dialed {
    Open(Contact),
    Bound(BoundInfo),
}

/// Connects once to a pairing endpoint (`host:port`). With `expected_fp` (the approved pending
/// fingerprint) a listener presenting another key fails the TLS handshake (§4.2 step 5); with
/// `None` (`nova node add`) the key is accepted and reported in `hello.fingerprint`.
/// A client that is already Bound answers [`PairError::AlreadyBound`]. A TCP connect that fails
/// or times out is [`PairError::Unreachable`].
pub async fn connect(endpoint: &str, expected_fp: Option<&str>) -> Result<Contact, PairError> {
    match dial(endpoint, expected_fp).await? {
        Dialed::Open(c) => Ok(c),
        Dialed::Bound(_) => Err(PairError::AlreadyBound),
    }
}

/// Like [`connect`], but a Bound client's answer is returned with what it pinned
/// ([`Dialed::Bound`]); an answer without those details is [`PairError::AlreadyBound`].
pub async fn dial(endpoint: &str, expected_fp: Option<&str>) -> Result<Dialed, PairError> {
    let tcp = timeout(STEP_TIMEOUT, TcpStream::connect(endpoint))
        .await
        .map_err(|_| PairError::Unreachable("connect timed out".into()))?
        .map_err(|e| PairError::Unreachable(e.to_string()))?;
    let cfg = pairing_client_config(expected_fp.map(str::to_owned))?;
    let name = ServerName::try_from("nova-pairing").expect("static name");
    let tls = timeout(
        STEP_TIMEOUT,
        TlsConnector::from(Arc::new(cfg)).connect(name, tcp),
    )
    .await
    .map_err(|_| PairError::Timeout("tls"))?
    .map_err(|e| PairError::Tls(e.to_string()))?;
    let no_cert = || PairError::Tls("no peer certificate".into());
    let tls_fp = {
        let certs = tls.get_ref().1.peer_certificates().ok_or_else(no_cert)?;
        cert_spki_fingerprint(certs.first().ok_or_else(no_cert)?)?
    };
    let mut ch = Chan::new(tls);
    match ch.recv().await? {
        Msg::AlreadyBound {
            core: Some(core_fingerprint),
            cert: Some(cert),
        } => Ok(Dialed::Bound(BoundInfo {
            core_fingerprint,
            cert: unhex(&cert)?,
        })),
        Msg::AlreadyBound { .. } => Err(PairError::AlreadyBound),
        Msg::Hello(h) if h.fingerprint == tls_fp => Ok(Dialed::Open(Contact { ch, hello: h })),
        Msg::Hello(_) => Err(PairError::Protocol(
            "hello fingerprint differs from the TLS key".into(),
        )),
        _ => Err(PairError::Protocol("expected hello".into())),
    }
}

impl Contact {
    /// Fetches the CSR (DER) and checks that it is made by the key announced and used for TLS.
    pub async fn fetch_csr(&mut self) -> Result<Vec<u8>, PairError> {
        self.ch.send(&Msg::CsrRequest).await?;
        match self.ch.recv().await? {
            Msg::Csr { csr } => {
                let der = unhex(&csr)?;
                if csr_fingerprint(&der)? != self.hello.fingerprint {
                    return Err(PairError::Protocol(
                        "CSR key differs from the pairing key".into(),
                    ));
                }
                Ok(der)
            }
            Msg::AlreadyBound { .. } => Err(PairError::AlreadyBound),
            _ => Err(PairError::Protocol("expected csr".into())),
        }
    }

    /// Sends the signed bundle; `Ok` only when the client validated it and entered Bound.
    pub async fn send_bundle(mut self, b: &SignedBundle) -> Result<(), PairError> {
        self.ch
            .send(&Msg::Bundle {
                bundle: hex(&b.bundle),
                sig: hex(&b.sig),
            })
            .await?;
        match self.ch.recv().await? {
            Msg::Bound => Ok(()),
            Msg::AlreadyBound { .. } => Err(PairError::AlreadyBound),
            Msg::Rejected { reason } => Err(PairError::Rejected(reason)),
            _ => Err(PairError::Protocol("expected bound".into())),
        }
    }
}
