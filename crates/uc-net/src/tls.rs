//! TLS for FTPS: system root certificates plus those the user accepted.

use crate::{HostCheck, HostKind, NetOptions, Prompter};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        ClientSessionStore, Resumption, WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use std::{collections::HashSet, fmt, io::Write, path::PathBuf, sync::Arc};
use uc_core::{VfsError, VfsResult};

struct Verifier {
    /// `None` when the system has no usable roots: then everything is asked.
    system: Option<Arc<WebPkiServerVerifier>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
    host: String,
    port: u16,
    file: Option<PathBuf>,
    accepted: parking_lot::Mutex<HashSet<String>>,
    prompter: Arc<dyn Prompter>,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Verifier({}:{})", self.host, self.port)
    }
}

impl Verifier {
    fn line(&self, fingerprint: &str) -> String {
        format!("{}:{} {fingerprint}", self.host, self.port)
    }
}

fn reason(e: &Error) -> String {
    use rustls::CertificateError as C;
    match e {
        // Self-signed certificates are often marked as an authority.
        Error::InvalidCertificate(C::UnknownIssuer | C::Other(_)) => {
            "it is not signed by an authority known to this system".into()
        }
        Error::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => "it has expired".into(),
        Error::InvalidCertificate(C::NotValidForName | C::NotValidForNameContext { .. }) => {
            "it was issued for another server".into()
        }
        e => e.to_string(),
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let reason = match &self.system {
            Some(s) => match s.verify_server_cert(cert, intermediates, name, ocsp, now) {
                Ok(v) => return Ok(v),
                Err(e) => reason(&e),
            },
            None => "no trusted root certificates on this system".into(),
        };
        let hash = ring::digest::digest(&ring::digest::SHA256, cert);
        let fingerprint =
            hash.as_ref().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
        let line = self.line(&fingerprint);
        // Held while asking: data connections must not ask a second time.
        let mut accepted = self.accepted.lock();
        if accepted.contains(&line) {
            return Ok(ServerCertVerified::assertion());
        }
        let check = HostCheck {
            kind: HostKind::Certificate,
            host: self.host.clone(),
            port: self.port,
            detail: reason,
            fingerprint,
        };
        if !self.prompter.trust(&check) {
            return Err(Error::General("the certificate was not accepted".into()));
        }
        if let Some(f) = &self.file {
            // Not being able to remember it only means another question.
            let _ = f.parent().map(std::fs::create_dir_all);
            let _ = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(f)
                .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
        }
        accepted.insert(line);
        Ok(ServerCertVerified::assertion())
    }

    // Accepting an unknown certificate never skips the proof that the server
    // owns its key.
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            m,
            c,
            d,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            m,
            c,
            d,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// How to talk to one server, with every version and with TLS 1.2 only.
pub struct Tls {
    any: ClientConfig,
    old: ClientConfig,
}

impl Tls {
    /// For one control connection and its data connections.
    pub fn with(&self, sessions: Arc<dyn ClientSessionStore>, tls12: bool) -> Arc<ClientConfig> {
        let mut c = if tls12 { self.old.clone() } else { self.any.clone() };
        c.resumption = Resumption::store(sessions);
        Arc::new(c)
    }
}

fn basics() -> (Arc<rustls::crypto::CryptoProvider>, RootCertStore) {
    // Deprecated for lacking post-quantum key exchange, which FTPS servers do
    // not offer. The alternative would bring a C and assembler toolchain.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    (provider, roots)
}

/// Only what the system trusts. The user is not asked about anything else.
pub fn strict() -> VfsResult<ClientConfig> {
    let (provider, roots) = basics();
    Ok(ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .map_err(|e| VfsError::io(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

pub fn config(
    host: &str,
    port: u16,
    o: &NetOptions,
    prompter: Arc<dyn Prompter>,
) -> VfsResult<Tls> {
    let (provider, roots) = basics();
    let system =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build().ok();
    let accepted = o
        .trusted_certificates
        .as_ref()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|t| t.lines().map(|l| l.trim().to_string()).collect())
        .unwrap_or_default();
    let v = Arc::new(Verifier {
        system,
        provider: provider.clone(),
        host: host.into(),
        port,
        file: o.trusted_certificates.clone(),
        accepted: parking_lot::Mutex::new(accepted),
        prompter,
    });
    let config = |versions| {
        let c = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(|e| VfsError::io(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(v.clone())
            .with_no_client_auth();
        VfsResult::Ok(c)
    };
    Ok(Tls { any: config(rustls::ALL_VERSIONS)?, old: config(&[&rustls::version::TLS12])? })
}
