//! Pinned HTTPS to public Monero nodes on mainnet (PENDING #87, option (d),
//! owner 2026-12-18; reviewed before mainnet).
//!
//! Each public mainnet node is reached over HTTPS only, and its server must
//! pass two checks, both:
//!
//! - **The usual ones:** a chain to a root in Mozilla's store (the same
//!   `webpki-roots` ureq uses), the host name, validity dates: rustls's own
//!   [`WebPkiServerVerifier`], unchanged.
//! - **Its pin:** the SHA-256 of the server certificate's
//!   SubjectPublicKeyInfo (its public key, DER, with the outer SEQUENCE) is
//!   one of the pins kept for that node. The key is pinned, not the
//!   certificate, so a renewal that keeps the key keeps working.
//! - **Or, for a node marked [`Fallback::LetsEncrypt`], a Let's Encrypt
//!   chain:** when its key isn't pinned (a renewal made a new key), the same
//!   certificate also passes a second verifier whose only trust anchors are
//!   Let's Encrypt's own roots (ISRG's, from the same Mozilla store), for
//!   the same host name and dates (owner, 2026-12-18). Without it a renewal
//!   with a new key dropped the node until a release updated its pin, and
//!   with two of three nodes gone XMR stopped. What it gives up: anyone who
//!   can get a Let's Encrypt certificate for that exact host name passes,
//!   where a key pin refuses them; every other certificate authority is
//!   still refused. The usual checks always come first, and the rule that
//!   two operators must agree is unchanged.
//!
//!   "That exact host name" includes a wildcard certificate covering it
//!   (`*.example.com` for `node.example.com`), as rustls matches names;
//!   getting one needs control of the parent domain's DNS, which already
//!   controls the host. So with the fallback on, a node's pin protects only
//!   against authorities other than Let's Encrypt: anyone who can pass Let's
//!   Encrypt's own check for the host (by hijacking its DNS or its routing,
//!   say) passes here too, and only the two-operators rule stands against
//!   that. Neither verifier checks revocation (OCSP/CRL), as before.
//!
//! No cryptography of our own: certificate parsing and signatures are
//! rustls's and rustls-webpki's, the hash is RustCrypto's `sha2`.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore};
use sha2::{Digest, Sha256};

/// The SHA-256 of a certificate's SubjectPublicKeyInfo.
pub type SpkiPin = [u8; 32];

pub use crate::node::Fallback;

/// Let's Encrypt's roots, by their exact subject names (the DER contents of
/// each root's Name, as `webpki-roots` keeps them): matched whole, never by
/// a part of the name, so no other organisation's root can match.
///
/// - ISRG Root X1 and X2: in the root store today.
/// - Root YR (`C=US, O=ISRG, CN=Root YR`): the root of Let's Encrypt's
///   newer chains (YR1/YR2). Not in the store yet; all three mainnet nodes
///   send it cross-signed by ISRG Root X1 (checked 2026-12-19), so their
///   chains end at X1. Listed so
///   that once Mozilla adds it, chains that stop at it still pass. Its
///   name was taken from that cross-signed certificate (2026-12-19).
///   (Its ECDSA sibling, Root YE, isn't listed: no certificate of it has
///   been seen to copy the name from.)
const LETSENCRYPT_ROOT_SUBJECTS: &[&[u8]] = &[
    b"1\x0b0\t\x06\x03U\x04\x06\x13\x02US1)0'\x06\x03U\x04\n\x13 Internet Security Research Group1\x150\x13\x06\x03U\x04\x03\x13\x0cISRG Root X1",
    b"1\x0b0\t\x06\x03U\x04\x06\x13\x02US1)0'\x06\x03U\x04\n\x13 Internet Security Research Group1\x150\x13\x06\x03U\x04\x03\x13\x0cISRG Root X2",
    b"1\x0b0\t\x06\x03U\x04\x06\x13\x02US1\r0\x0b\x06\x03U\x04\n\x13\x04ISRG1\x100\x0e\x06\x03U\x04\x03\x13\x07Root YR",
];

/// Mozilla's roots that are Let's Encrypt's, by exact subject name.
fn letsencrypt_roots() -> RootCertStore {
    RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS
            .iter()
            .filter(|anchor| LETSENCRYPT_ROOT_SUBJECTS.contains(&anchor.subject.as_ref()))
            .cloned()
            .collect(),
    }
}

/// rustls's usual verifier, trusting Let's Encrypt's roots only.
fn letsencrypt_verifier() -> Result<Arc<dyn ServerCertVerifier>, TlsError> {
    let roots = letsencrypt_roots();
    if roots.is_empty() {
        return Err(TlsError::Setup(
            "no Let's Encrypt root in the root store".into(),
        ));
    }
    WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .map_err(|e| TlsError::Setup(e.to_string()))
        .map(|v| v as Arc<dyn ServerCertVerifier>)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TlsError {
    #[error("a pinned node needs at least one pin")]
    NoPins,
    #[error("the TLS setup failed ({0})")]
    Setup(String),
}

/// The SHA-256 of the SubjectPublicKeyInfo of certificate `der`, or `None`
/// if it doesn't parse as a certificate.
pub fn spki_sha256(der: &CertificateDer<'_>) -> Option<SpkiPin> {
    let cert = webpki::EndEntityCert::try_from(der).ok()?;
    let spki = cert.subject_public_key_info();
    Some(Sha256::digest(spki.as_ref()).into())
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// rustls's usual verifier over Mozilla's roots, as ureq builds it.
fn webpki_verifier() -> Result<Arc<dyn ServerCertVerifier>, TlsError> {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .map_err(|e| TlsError::Setup(e.to_string()))?;
    Ok(verifier)
}

/// The usual checks, then the pin, or failing that the fallback's chain. A
/// node that passes neither is refused like a bad certificate.
#[derive(Debug)]
pub struct PinnedVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    pins: Vec<SpkiPin>,
    fallback: Option<Arc<dyn ServerCertVerifier>>,
}

impl PinnedVerifier {
    /// Over `inner` (rustls's usual verifier; a test root store in tests).
    pub fn new(inner: Arc<dyn ServerCertVerifier>, pins: &[SpkiPin]) -> Result<Self, TlsError> {
        if pins.is_empty() {
            return Err(TlsError::NoPins);
        }
        Ok(PinnedVerifier {
            inner,
            pins: pins.to_vec(),
            fallback: None,
        })
    }

    /// As [`Self::new`], and a certificate whose key isn't pinned still
    /// passes if `fallback` (a verifier over Let's Encrypt's roots only)
    /// accepts it too.
    pub fn with_fallback(
        inner: Arc<dyn ServerCertVerifier>,
        pins: &[SpkiPin],
        fallback: Arc<dyn ServerCertVerifier>,
    ) -> Result<Self, TlsError> {
        let mut v = Self::new(inner, pins)?;
        v.fallback = Some(fallback);
        Ok(v)
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Chain, host name and dates first, exactly as without a pin.
        let verified = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if matches!(spki_sha256(end_entity), Some(pin) if self.pins.contains(&pin)) {
            return Ok(verified);
        }
        // Not pinned: only a chain the fallback (Let's Encrypt's roots
        // only) also accepts, for the same name and dates.
        if let Some(fallback) = &self.fallback {
            if fallback
                .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
                .is_ok()
            {
                return Ok(verified);
            }
        }
        Err(rustls::Error::InvalidCertificate(
            CertificateError::ApplicationVerificationFailure,
        ))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// A client setup whose server must pass the usual checks and carry one of
/// `pins`, or with [`Fallback::LetsEncrypt`] a Let's Encrypt chain.
pub fn pinned_config(pins: &[SpkiPin], fallback: Fallback) -> Result<Arc<ClientConfig>, TlsError> {
    let verifier = Arc::new(match fallback {
        Fallback::None => PinnedVerifier::new(webpki_verifier()?, pins)?,
        Fallback::LetsEncrypt => {
            PinnedVerifier::with_fallback(webpki_verifier()?, pins, letsencrypt_verifier()?)?
        }
    });
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| TlsError::Setup(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    // A test root and two server certificates for `node.example` it signed,
    // each with its own P-256 key (made with openssl on 2026-12-06, valid
    // to 2126; their private keys were never kept).
    const ROOT: &[u8] = include_bytes!("testdata/ca.der");
    const LEAF_A: &[u8] = include_bytes!("testdata/leaf_a.der");
    const LEAF_B: &[u8] = include_bytes!("testdata/leaf_b.der");
    // `openssl x509 -pubkey -noout | openssl pkey -pubin -outform der |
    // openssl dgst -sha256` of each.
    const PIN_A: &str = "fd29ec5f7c595a10cb41aa5c439648b38b48bd09d24e4085f7471a01c6880ff3";
    const PIN_B: &str = "f461878a481c5d504ef56adcab1ccbd452d0650203fa1fe3fac910e70b07942b";
    /// 2027-01-01, inside the test certificates' dates.
    const NOW: u64 = 1_798_761_600;

    fn pin(hex_text: &str) -> SpkiPin {
        let mut out = [0u8; 32];
        hex::decode_to_slice(hex_text, &mut out).unwrap();
        out
    }

    fn test_roots() -> Arc<dyn ServerCertVerifier> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ROOT.to_vec())).unwrap();
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
            .build()
            .unwrap()
    }

    fn check(pins: &[SpkiPin], leaf: &[u8], host: &str) -> Result<(), rustls::Error> {
        let v = PinnedVerifier::new(test_roots(), pins).unwrap();
        let name = ServerName::try_from(host.to_string()).unwrap();
        v.verify_server_cert(
            &CertificateDer::from(leaf.to_vec()),
            &[],
            &name,
            &[],
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(NOW)),
        )
        .map(|_| ())
    }

    #[test]
    fn the_key_hash_is_openssls() {
        assert_eq!(
            spki_sha256(&CertificateDer::from(LEAF_A.to_vec())),
            Some(pin(PIN_A))
        );
        assert_eq!(
            spki_sha256(&CertificateDer::from(LEAF_B.to_vec())),
            Some(pin(PIN_B))
        );
        assert_eq!(spki_sha256(&CertificateDer::from(vec![0x30, 0])), None);
    }

    #[test]
    fn a_matching_pin_passes() {
        assert!(check(&[pin(PIN_A)], LEAF_A, "node.example").is_ok());
        // One of several pins (a key change announced ahead).
        assert!(check(&[pin(PIN_B), pin(PIN_A)], LEAF_A, "node.example").is_ok());
    }

    #[test]
    fn a_key_not_pinned_is_refused_though_its_certificate_is_good() {
        // Leaf B chains to the same root, for the same name: only its key
        // differs.
        assert!(check(&[pin(PIN_B)], LEAF_B, "node.example").is_ok());
        assert_eq!(
            check(&[pin(PIN_A)], LEAF_B, "node.example"),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure
            ))
        );
    }

    #[test]
    fn the_pin_never_replaces_the_usual_checks() {
        // The right key for another name, or an untrusted chain: refused.
        assert!(check(&[pin(PIN_A)], LEAF_A, "other.example").is_err());
        let real_roots = PinnedVerifier::new(webpki_verifier().unwrap(), &[pin(PIN_A)]).unwrap();
        let name = ServerName::try_from("node.example".to_string()).unwrap();
        assert!(real_roots
            .verify_server_cert(
                &CertificateDer::from(LEAF_A.to_vec()),
                &[],
                &name,
                &[],
                UnixTime::since_unix_epoch(std::time::Duration::from_secs(NOW)),
            )
            .is_err());
    }

    #[test]
    fn no_pins_is_refused() {
        assert_eq!(
            PinnedVerifier::new(test_roots(), &[]).err(),
            Some(TlsError::NoPins)
        );
        assert!(pinned_config(&[], Fallback::None).is_err());
        assert!(pinned_config(&[], Fallback::LetsEncrypt).is_err());
        assert!(pinned_config(&[pin(PIN_A)], Fallback::None).is_ok());
        assert!(pinned_config(&[pin(PIN_A)], Fallback::LetsEncrypt).is_ok());
    }

    fn check_with(
        pins: &[SpkiPin],
        fallback: Arc<dyn ServerCertVerifier>,
        leaf: &[u8],
        host: &str,
    ) -> Result<(), rustls::Error> {
        let v = PinnedVerifier::with_fallback(test_roots(), pins, fallback).unwrap();
        let name = ServerName::try_from(host.to_string()).unwrap();
        v.verify_server_cert(
            &CertificateDer::from(leaf.to_vec()),
            &[],
            &name,
            &[],
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(NOW)),
        )
        .map(|_| ())
    }

    /// A renewal with a new key: leaf B, not pinned, passes when the
    /// fallback's roots (here the test root, standing in for Let's
    /// Encrypt's) also accept its chain; refused when they don't.
    #[test]
    fn an_unpinned_key_passes_only_through_the_fallbacks_roots() {
        assert!(check_with(&[pin(PIN_A)], test_roots(), LEAF_B, "node.example").is_ok());
        // A fallback over other roots (Mozilla's, which don't hold the test
        // root): the same certificate is refused.
        assert_eq!(
            check_with(
                &[pin(PIN_A)],
                webpki_verifier().unwrap(),
                LEAF_B,
                "node.example"
            ),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure
            ))
        );
        // The pinned key still passes whatever the fallback says.
        assert!(check_with(
            &[pin(PIN_A)],
            webpki_verifier().unwrap(),
            LEAF_A,
            "node.example"
        )
        .is_ok());
    }

    /// The fallback never replaces the usual checks or the host name: a
    /// certificate for another name is refused before it is asked.
    #[test]
    fn the_fallback_never_replaces_the_usual_checks() {
        assert!(check_with(&[pin(PIN_A)], test_roots(), LEAF_B, "other.example").is_err());
        assert!(check_with(&[pin(PIN_A)], test_roots(), LEAF_A, "other.example").is_err());
        // Usual checks over real roots: the test chain fails first, so the
        // fallback (which would accept it) never gets the chance.
        let v =
            PinnedVerifier::with_fallback(webpki_verifier().unwrap(), &[pin(PIN_B)], test_roots())
                .unwrap();
        let name = ServerName::try_from("node.example".to_string()).unwrap();
        assert!(v
            .verify_server_cert(
                &CertificateDer::from(LEAF_B.to_vec()),
                &[],
                &name,
                &[],
                UnixTime::since_unix_epoch(std::time::Duration::from_secs(NOW)),
            )
            .is_err());
    }

    /// The fallback trusts Let's Encrypt's roots and nothing else.
    #[test]
    fn the_letsencrypt_store_holds_only_isrg_roots() {
        let roots = letsencrypt_roots();
        // Exactly ISRG Root X1 and X2 in today's store. If a webpki-roots
        // update changes this (Root YR added, or a root dropped), look at
        // the list before changing the number.
        let found: std::collections::BTreeSet<&[u8]> =
            roots.roots.iter().map(|a| a.subject.as_ref()).collect();
        let expected: std::collections::BTreeSet<&[u8]> =
            LETSENCRYPT_ROOT_SUBJECTS[..2].iter().copied().collect();
        assert_eq!(roots.roots.len(), 2, "ISRG Root X1 and X2 expected");
        assert_eq!(found, expected, "exactly ISRG Root X1 and X2");
    }

    // Real chains captured on 2026-12-19 (`openssl s_client -showcerts`):
    // Seth's mainnet node (Let's Encrypt: leaf <- YR2 <- Root YR, cross-signed
    // by ISRG Root X1) and www.google.com (Google Trust Services: leaf <- WR2
    // <- GTS Root R1, cross-signed by GlobalSign Root CA). Both chains are to
    // roots in Mozilla's store. Public certificates only.
    const LE_LEAF: &[u8] = include_bytes!("testdata/le_leaf.der");
    const LE_YR2: &[u8] = include_bytes!("testdata/le_yr2.der");
    const LE_ROOT_YR_BY_X1: &[u8] = include_bytes!("testdata/le_root_yr_by_x1.der");
    const GTS_LEAF: &[u8] = include_bytes!("testdata/gts_leaf.der");
    const GTS_WR2: &[u8] = include_bytes!("testdata/gts_wr2.der");
    const GTS_R1_BY_GLOBALSIGN: &[u8] = include_bytes!("testdata/gts_r1_by_globalsign.der");
    /// When they were captured: inside both chains' dates.
    const CAPTURED: u64 = 1_797_646_143;

    /// The real verifiers over a real chain: rustls's usual checks over
    /// Mozilla's roots, a pin that isn't this key's, and `fallback`.
    fn check_real(
        fallback: Option<Arc<dyn ServerCertVerifier>>,
        chain: &[&[u8]],
        host: &str,
    ) -> Result<(), rustls::Error> {
        let wrong_pin = [[0x11u8; 32]];
        let v = match fallback {
            Some(f) => PinnedVerifier::with_fallback(webpki_verifier().unwrap(), &wrong_pin, f),
            None => PinnedVerifier::new(webpki_verifier().unwrap(), &wrong_pin),
        }
        .unwrap();
        let intermediates: Vec<CertificateDer<'_>> = chain[1..]
            .iter()
            .map(|c| CertificateDer::from(c.to_vec()))
            .collect();
        v.verify_server_cert(
            &CertificateDer::from(chain[0].to_vec()),
            &intermediates,
            &ServerName::try_from(host.to_string()).unwrap(),
            &[],
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(CAPTURED)),
        )
        .map(|_| ())
    }

    /// A good public chain from another certificate authority, its key not
    /// pinned: the usual checks pass it, the Let's Encrypt fallback refuses
    /// it. This is the fallback's promise: every other authority refused.
    #[test]
    fn another_authoritys_good_chain_is_refused_by_the_fallback() {
        let gts: &[&[u8]] = &[GTS_LEAF, GTS_WR2, GTS_R1_BY_GLOBALSIGN];
        // The chain itself is good: rustls's usual verifier accepts it.
        let intermediates = [
            CertificateDer::from(GTS_WR2.to_vec()),
            CertificateDer::from(GTS_R1_BY_GLOBALSIGN.to_vec()),
        ];
        assert!(webpki_verifier()
            .unwrap()
            .verify_server_cert(
                &CertificateDer::from(GTS_LEAF.to_vec()),
                &intermediates,
                &ServerName::try_from("www.google.com".to_string()).unwrap(),
                &[],
                UnixTime::since_unix_epoch(std::time::Duration::from_secs(CAPTURED)),
            )
            .is_ok());
        let refused = Err(rustls::Error::InvalidCertificate(
            CertificateError::ApplicationVerificationFailure,
        ));
        assert_eq!(
            check_real(Some(letsencrypt_verifier().unwrap()), gts, "www.google.com"),
            refused
        );
        assert_eq!(check_real(None, gts, "www.google.com"), refused);
    }

    /// A real Let's Encrypt chain whose key isn't pinned (a renewal with a
    /// new key) passes through the fallback, for its own host name only.
    #[test]
    fn a_real_letsencrypt_chain_passes_through_the_fallback() {
        let le: &[&[u8]] = &[LE_LEAF, LE_YR2, LE_ROOT_YR_BY_X1];
        assert!(check_real(
            Some(letsencrypt_verifier().unwrap()),
            le,
            "node.sethforprivacy.com"
        )
        .is_ok());
        // Without the fallback the unpinned key is refused.
        assert!(check_real(None, le, "node.sethforprivacy.com").is_err());
        // Another host name: refused by the usual checks first.
        assert!(check_real(
            Some(letsencrypt_verifier().unwrap()),
            le,
            "xmr-node.cakewallet.com"
        )
        .is_err());
    }
}
