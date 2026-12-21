//! The pool's TLS key for stratum (ADR 0118): a long-lived certificate whose
//! SHA-256 the wallet and `kstd-miner` pin, so it needs no certificate
//! authority and no renewals. Replacing the key means a new fingerprint in
//! a release, as moving the pool does.

use std::path::Path;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};

/// The server configuration from a PEM certificate (the pool's own, first)
/// and its PEM private key, and the certificate's fingerprint (SHA-256 of
/// its DER, in hex) for the release to pin.
pub fn load(cert_pem: &Path, key_pem: &Path) -> Result<(Arc<ServerConfig>, String), String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_pem)
        .and_then(|certs| certs.collect())
        .map_err(|e| {
            format!(
                "couldn't read the TLS certificate {}: {e}",
                cert_pem.display()
            )
        })?;
    let first = certs
        .first()
        .ok_or_else(|| format!("no certificate in {}", cert_pem.display()))?;
    let fingerprint = hex::encode(Sha256::digest(first.as_ref()));
    let key = PrivateKeyDer::from_pem_file(key_pem)
        .map_err(|e| format!("couldn't read the TLS key {}: {e}", key_pem.display()))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_no_client_auth().with_single_cert(certs, key))
        .map_err(|e| format!("the TLS key and certificate don't work together: {e}"))?;
    Ok((Arc::new(config), fingerprint))
}
