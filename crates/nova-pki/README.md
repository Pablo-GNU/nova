# nova-pki

PKI for nova-core, CNSA 2.0 profile (`docs/design/phase-1.md` §4, §5.4, D17; nova-control §4.3).
Library only: no sockets, no server or client loops (those are T4). `#![forbid(unsafe_code)]`.
Does not depend on nova-core.

## Profile

| Element | Choice |
|---------|--------|
| Signatures / certificates | ML-DSA-87 (CA self-signed, client, server) |
| TLS | TLS 1.3 only, `TLS13_AES_256_GCM_SHA384`, key exchange `MLKEM1024` only (pure: no hybrid, no X25519), signature verification ML-DSA-87 only |
| Fingerprints | SHA-384, lowercase hex (certificate DER, or SubjectPublicKeyInfo for keys) |
| Stack (pinned) | rustls `=0.23.49` (aws_lc_rs), rustls-webpki `=0.103.17`, rcgen `=0.14.12`, aws-lc-rs `=1.20.0`, x509-parser 0.18 |

Caveats: the ML-KEM/ML-DSA TLS codepoints are IETF drafts (interop outside this stack is not
guaranteed; keep versions pinned); the aws-lc-rs build is non-FIPS, so these are CNSA 2.0
algorithms but not a validated cryptographic module. The build needs a C compiler (aws-lc-sys).

## API

- `Ca::generate(now)`, `Ca::save(dir)`, `Ca::load(dir)`: files `ca.crt` (PEM) and `ca.key`
  (PKCS#8 PEM, mode `0600` from creation on Unix). CA validity 10 years. `save` **refuses**
  (`Error::CaExists`) when either file already exists: there is no replace, rotation is a manual
  procedure. Files are staged as fsynced temp files in the same directory and moved into place
  without clobbering, so a new key is never paired with an old cert. `PkiKey::save` writes the
  same way (temp + fsync + rename, `0600`; a symlink at the target is replaced, not followed).
  Temp files are removed on every failure path. On a filesystem without hard links the move
  falls back to creating the final name exclusively (never clobbering) and fsyncing; a crash
  there can leave a partial file. If a crash leaves `ca.key` without `ca.crt`, `Ca::load` and
  `Ca::save` return `Error::IncompleteCa`: move `ca.key` out of the CA directory and back it up (never delete it blindly), investigate
  why the save was interrupted, then generate the CA again. The link fallback applies only to
  "hard links unsupported" errors (`Unsupported`, `PermissionDenied`, `CrossesDevices`); any other
  error (no space, I/O, ...) propagates.
- `PkiKey`: ML-DSA-87 key pair for clients, controls and the core server. `generate`, `save`/`load`
  (`0600`), `csr_der()`, `spki_fingerprint()`.
- `Ca::issue_client(csr_der, id, role, now)`: the client sends a **CSR** (design §4.2 step 5);
  the CSR signature is verified and only its public key is used. Certificate: valid from
  `now - 5 min` (clock skew) to `now + 30 days`, random 20-byte serial (lowercase hex, the key
  for `Store::cert_status`), SAN URIs `urn:nova:id:<id>` and `urn:nova:role:<node|control>`,
  EKU clientAuth, not a CA. Node ids: `[a-z0-9._-]` segments separated by `/` (max 128).
  Control ids: `^[a-z0-9-]+$` only (no `.`, `_` or `/`, nova-control §4.1), max 128; enforced at
  issuance and in `verify_client_chain`. Issuance fails with `Error::CaNotValid` when `now` is
  outside the CA certificate's validity, and the leaf `not_before`/`not_after` are **clamped** to
  the CA's window (a leaf never outlives the CA; `IssuedCert` reports the clamped values).
- `Ca::issue_server(names, &PkiKey, now)`: serverAuth certificate for DNS names/IPs
  (core: `server.example.com`), 1 year.
- `csr_fingerprint(csr_der)`: SHA-384 of the public key in a verified CSR, equal to
  `PkiKey::spki_fingerprint()` of the signer (compare with the approved pending fingerprint).
- `verify_client_chain(chain, ca_cert_der, now)`: webpki verification at the injected time,
  ML-DSA-87 only, an **explicit** clientAuth EKU (no EKU extension = `Untrusted`). Returns `ClientIdentity { id, role, serial, fingerprint }`. Rejects
  (`VerifyError`): `Expired`, `NotYetValid`, `Untrusted` (other CA, wrong EKU, non-ML-DSA-87
  signature or key), `Malformed`, `Identity` (no id, duplicate id, duplicate/unknown role SAN, bad
  id). Role absent = `node`.
- `cnsa_provider()`, `server_config(ca, chain, key)`, `client_config(ca, chain, key)`: rustls
  configs. The server requires a client certificate (`WebPkiClientVerifier`); the client sends a
  single MLKEM1024 key share (custom `kx_selector`), so a classical-only peer fails the handshake.

- Pairing (T5): `Ca::sign_message` / `verify_ca_signature(ca_cert, msg, sig)` (ML-DSA-87 over the pairing bundle);
  `pairing_server_config(&PkiKey)` (self-signed certificate of the client key, no client auth, same CNSA suite/group),
  `pairing_client_config(Option<fingerprint>)` (accepts only that key, or any key when `None`; the certificate chain
  and validity are deliberately not checked, the key is pinned), `cert_spki_fingerprint(cert_der)`.

## Revocation is the caller's job

`verify_client_chain` proves "issued by this CA, in validity, well-formed identity" and nothing
about revocation. After it, callers must:

1. `Store::cert_status(&identity.serial)` (nova-core) and **fail closed**: accept only `Valid`;
   `Revoked` and `Unknown` are both rejections;
2. check `identity.role` equals the role stored for the node (nova-control §4.2).

## Tests

`cargo test -p nova-pki`: `tests/pki.rs` (CA round trip, file modes, certificate fields,
verification accept/reject with injected time) and `tests/tls.rs` (in-memory mTLS handshake:
negotiated suite and group, server sees id/role, other-CA client rejected, X25519-only client fails).
