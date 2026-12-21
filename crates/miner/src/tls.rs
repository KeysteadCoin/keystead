//! Stratum over TLS to the official pool, pinned to its key (ADR 0118).
//!
//! The pool's certificate is trusted only if its SHA-256 (over the DER, as
//! XMRig's `--tls-fingerprint` reads it) is the fingerprint this release
//! carries; no certificate authority is involved, and the certificate's
//! names and dates aren't read. The handshake's signature is still checked
//! against that certificate's key by rustls, so only the holder of the
//! pool's key can answer. The session code stays the plain one: it talks to
//! a loopback socket relayed into the TLS connection
//! ([`keystead_common::relay`]).

use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use keystead_common::relay;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, Error,
    SignatureScheme, StreamOwned,
};
use sha2::{Digest, Sha256};

/// A certificate's SHA-256, over its DER.
pub type Fingerprint = [u8; 32];

pub fn fingerprint_of(cert_der: &[u8]) -> Fingerprint {
    Sha256::digest(cert_der).into()
}

/// A fingerprint as written: 64 hex digits, colons allowed, either case.
pub fn parse_fingerprint(text: &str) -> Option<Fingerprint> {
    let digits: String = text.trim().chars().filter(|c| *c != ':').collect();
    hex::decode(digits).ok()?.try_into().ok()
}

/// Trusts exactly one certificate.
#[derive(Debug)]
struct Pinned {
    fingerprint: Fingerprint,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // The fingerprint is public: no need to compare in constant time.
        if fingerprint_of(end_entity) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// A client configuration that trusts only `pin`.
fn client_config(pin: Fingerprint) -> Result<Arc<ClientConfig>, Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(Pinned {
        fingerprint: pin,
        algorithms: provider.signature_verification_algorithms,
    });
    // TLS 1.3 only: both ends are ours (review L).
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Connects to the pool at `target` (named `host`) over TLS pinned to
/// `pin`, finishing the handshake within `timeout`, and returns a loopback
/// socket relayed into it: what's written there is sent encrypted, and the
/// pool's answers come out of it. The relay ends when either side closes.
pub fn connect_pinned(
    target: SocketAddr,
    host: &str,
    pin: Fingerprint,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "not a host name"))?;
    let config = client_config(pin).map_err(io::Error::other)?;
    let tcp = TcpStream::connect_timeout(&target, timeout)?;
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    let connection = ClientConnection::new(config, name).map_err(io::Error::other)?;
    let mut tls = StreamOwned::new(connection, tcp);
    // The handshake here, so a wrong key fails the connection at once, and
    // within `timeout` in all (review: no trickling it out).
    let deadline = Instant::now() + timeout;
    while tls.conn.is_handshaking() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "the handshake took too long",
            ));
        }
        tls.sock.set_read_timeout(Some(left))?;
        tls.conn.complete_io(&mut tls.sock).map_err(|e| {
            if e.kind() == ErrorKind::InvalidData {
                io::Error::new(
                    ErrorKind::InvalidData,
                    "the pool's key isn't the expected one",
                )
            } else {
                e
            }
        })?;
    }
    tls.sock.set_read_timeout(Some(relay::POLL))?;
    let (ours, theirs) = relay::local_pair()?;
    std::thread::spawn(move || {
        let _ = relay::relay(tls, theirs);
    });
    Ok(ours)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_read_with_or_without_colons() {
        let fp = fingerprint_of(b"certificate");
        let plain = hex::encode(fp);
        assert_eq!(parse_fingerprint(&plain), Some(fp));
        let colons: Vec<String> = fp.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(parse_fingerprint(&colons.join(":")), Some(fp));
        assert_eq!(parse_fingerprint("abcd"), None);
        assert_eq!(parse_fingerprint(&"zz".repeat(32)), None);
    }
}
