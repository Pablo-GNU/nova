//! Messages on the pre-pairing channel and the signed bundle. One JSON object per line, inside
//! the pairing TLS session (§4.2). Not a nova-proto envelope: no node is authenticated yet.

use std::net::IpAddr;
use std::time::Duration;

use nova_pki::{cert_spki_fingerprint, verify_ca_signature, verify_client_chain, Ca};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::{App, PairError};

/// A line over this size is refused (a bundle holds two ML-DSA-87 certificates, ~35 KB as hex).
pub(crate) const MAX_LINE: u64 = 256 * 1024;
pub(crate) const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Signature domain separation: the bundle bytes are never signed bare.
const DOMAIN: &[u8] = b"nova-pairing-bundle-v1\0";

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn unhex(s: &str) -> Result<Vec<u8>, PairError> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return Err(PairError::Protocol("bad hex".into()));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| PairError::Protocol("bad hex".into()))
        })
        .collect()
}

/// What the unpaired client says when core connects (also the data `nova node add` learns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub name: String,
    pub os: String,
    pub user: String,
    pub app: App,
    /// SHA-384 of the client public key; must equal the TLS key's fingerprint.
    pub fingerprint: String,
    /// Fresh per connection; core copies it into the signed bundle (replay protection).
    pub nonce: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum Msg {
    Hello(Hello),
    /// A Bound client's answer (§4.4). `core` is the SHA-384 of the pinned core CA certificate and
    /// `cert` the pinned client certificate (DER, hex): the core that issued it can verify it
    /// and complete a record whose `bound` acknowledgement was lost.
    AlreadyBound {
        #[serde(default)]
        core: Option<String>,
        #[serde(default)]
        cert: Option<String>,
    },
    CsrRequest,
    Csr {
        csr: String,
    },
    Bundle {
        bundle: String,
        sig: String,
    },
    Bound,
    Rejected {
        reason: String,
    },
}

/// Line channel over any async stream.
pub(crate) struct Chan<S: tokio::io::AsyncRead + AsyncWrite + Unpin> {
    r: BufReader<tokio::io::ReadHalf<S>>,
    w: tokio::io::WriteHalf<S>,
}

impl<S: tokio::io::AsyncRead + AsyncWrite + Unpin> Chan<S> {
    pub(crate) fn new(s: S) -> Self {
        let (r, w) = tokio::io::split(s);
        Chan {
            r: BufReader::new(r),
            w,
        }
    }

    pub(crate) async fn send(&mut self, m: &Msg) -> Result<(), PairError> {
        let mut line = serde_json::to_vec(m).map_err(|e| PairError::Protocol(e.to_string()))?;
        line.push(b'\n');
        tokio::time::timeout(STEP_TIMEOUT, async {
            self.w.write_all(&line).await?;
            self.w.flush().await
        })
        .await
        .map_err(|_| PairError::Timeout("write"))??;
        Ok(())
    }

    pub(crate) async fn recv(&mut self) -> Result<Msg, PairError> {
        let mut buf = Vec::new();
        let n = tokio::time::timeout(
            STEP_TIMEOUT,
            (&mut self.r).take(MAX_LINE + 1).read_until(b'\n', &mut buf),
        )
        .await
        .map_err(|_| PairError::Timeout("read"))??;
        if n == 0 || buf.last() != Some(&b'\n') {
            return Err(PairError::Protocol("closed or oversized line".into()));
        }
        serde_json::from_slice(&buf).map_err(|e| PairError::Protocol(e.to_string()))
    }
}

fn is_cgnat(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(a) if a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64)
}

/// Address class only (§4.1): loopback, RFC 1918, link-local, IPv6 ULA/link-local, and
/// 100.64.0.0/10. That last range is CGNAT, of which Tailscale uses a part: whether a peer in
/// it is acceptable depends on the interface it arrived on, see [`is_lan_via`].
pub fn is_lan(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            a.is_private() || a.is_loopback() || a.is_link_local() || is_cgnat(ip.to_canonical())
        }
        IpAddr::V6(a) => {
            a.is_loopback()
                || a.segments()[0] & 0xfe00 == 0xfc00
                || a.segments()[0] & 0xffc0 == 0xfe80
        }
    }
}

/// LAN check for a connection: like [`is_lan`], but a 100.64.0.0/10 `remote` is accepted only
/// when the connection's `local` address is in that range too (it arrived through the Tailscale
/// interface). With an unknown or other `local` address it is refused.
pub fn is_lan_via(remote: IpAddr, local: Option<IpAddr>) -> bool {
    if is_cgnat(remote.to_canonical()) {
        return local.is_some_and(|l| is_cgnat(l.to_canonical()));
    }
    is_lan(remote)
}

/// The content core signs (§4.2 step 6): CA certificate, core addresses, node id, issued client
/// certificate and the nonce from the client's hello.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    pub node_id: String,
    pub role: String,
    pub nonce: String,
    pub core_addrs: Vec<String>,
    /// DER, lowercase hex.
    pub ca_cert: String,
    pub client_cert: String,
}

/// Exact signed bytes plus the ML-DSA-87 signature of the CA key over `DOMAIN || bundle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedBundle {
    pub bundle: Vec<u8>,
    pub sig: Vec<u8>,
}

impl Bundle {
    pub fn sign(&self, ca: &Ca) -> Result<SignedBundle, PairError> {
        let bundle = serde_json::to_vec(self).map_err(|e| PairError::Protocol(e.to_string()))?;
        let sig = ca.sign_message(&[DOMAIN, &bundle].concat())?;
        Ok(SignedBundle { bundle, sig })
    }
}

impl SignedBundle {
    /// Client-side validation (§4.2 step 7): signature against the CA key inside the bundle,
    /// nonce of this connection, the client certificate chains to that CA at `now`, carries
    /// `node_id` and the role of `app`, and holds *our* key (`own_fp`). `nonce: None`
    /// (reloading the stored bundle) skips the nonce check only.
    /// Trust on first use: nothing here proves who the core is (§4.4).
    pub fn verify(
        &self,
        nonce: Option<&str>,
        own_fp: &str,
        app: App,
        now: i64,
    ) -> Result<Bundle, PairError> {
        let bad = |m: &str| PairError::BadBundle(m.into());
        let b: Bundle = serde_json::from_slice(&self.bundle).map_err(|_| bad("malformed"))?;
        let ca = unhex(&b.ca_cert).map_err(|_| bad("malformed CA certificate"))?;
        verify_ca_signature(&ca, &[DOMAIN, &self.bundle].concat(), &self.sig)
            .map_err(|_| bad("signature does not verify"))?;
        if nonce.is_some_and(|n| b.nonce != n) {
            return Err(bad("nonce mismatch"));
        }
        if b.core_addrs.is_empty() {
            return Err(bad("no core address"));
        }
        let cert = unhex(&b.client_cert).map_err(|_| bad("malformed client certificate"))?;
        let id = verify_client_chain(&[cert.clone().into()], &ca, now)
            .map_err(|e| PairError::BadBundle(format!("client certificate: {e}")))?;
        if id.id != b.node_id || id.role != app.role() || b.role != id.role.as_str() {
            return Err(bad("identity or role does not match this client"));
        }
        if cert_spki_fingerprint(&cert).map_err(|_| bad("malformed client certificate"))? != own_fp
        {
            return Err(bad("certificate is for another key"));
        }
        Ok(b)
    }
}
