//! TLS for FTPS: system root certificates plus those the user accepted.

use crate::{
    Ask, AskKind, Field, HostCheck, HostKind, NetOptions, Prompter, ssh_config::expand_home,
};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        ClientSessionStore, Resumption, WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{
        CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime, pem::PemObject,
    },
};
use std::{collections::HashSet, fmt, io::Write, path::PathBuf, sync::Arc};
use uc_core::{VfsError, VfsErrorKind as Kind, VfsResult};
use uc_vault::Connection;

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

type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

/// The certificate that the user shows to the server.
fn identity(c: &Connection, prompter: &Arc<dyn Prompter>) -> VfsResult<Option<Identity>> {
    if c.certificate.is_empty() {
        return Ok(None);
    }
    let f = expand_home(&c.certificate);
    let bad = |m: &str| VfsError::new(Kind::InvalidInput, m).at(f.display());
    let pem = std::fs::read(&f).map_err(|e| VfsError::from(e).at(f.display()))?;
    let certs: Vec<_> = CertificateDer::pem_slice_iter(&pem).filter_map(|c| c.ok()).collect();
    if certs.is_empty() {
        return Err(bad("there is no certificate in PEM format in this file"));
    }
    if let Ok(key) = PrivateKeyDer::from_pem_slice(&pem) {
        return Ok(Some((certs, key)));
    }
    let text = String::from_utf8_lossy(&pem);
    let (start, end) =
        ("-----BEGIN ENCRYPTED PRIVATE KEY-----", "-----END ENCRYPTED PRIVATE KEY-----");
    let block = text
        .find(start)
        .and_then(|a| Some(&text[a..a + text[a..].find(end)? + end.len()]))
        .ok_or_else(|| bad("there is no usable private key in this file"))?;
    let (_, der) =
        pkcs8::SecretDocument::from_pem(block).map_err(|_| bad("the private key is damaged"))?;
    let key = pkcs8::EncryptedPrivateKeyInfoRef::try_from(der.as_bytes())
        .map_err(|_| bad("the private key is damaged"))?;
    use pkcs8::pkcs5::Error as E;
    let mut pass = c.passphrase.clone();
    for attempt in 0..4 {
        let known = (!pass.is_empty()).then(|| key.decrypt(pass.expose()));
        match known {
            Some(Ok(k)) => {
                let k = PrivatePkcs8KeyDer::from(k.as_bytes().to_vec());
                return Ok(Some((certs, k.into())));
            }
            // No other passphrase would help.
            Some(Err(pkcs8::Error::EncryptedPrivateKey(
                E::NoPbes1CryptSupport
                | E::UnsupportedAlgorithm { .. }
                | E::AlgorithmParametersInvalid { .. },
            ))) => {
                return Err(bad("the private key is encrypted in a way that is not supported; \
                     openssl pkcs8 -topk8 -v2 aes256 converts it"));
            }
            _ => {}
        }
        if attempt == 3 {
            break;
        }
        let ask = Ask {
            kind: AskKind::Passphrase(f.display().to_string()),
            target: c.host.clone(),
            fields: vec![Field { label: "Passphrase".into(), echo: false }],
            retry: attempt > 0,
        };
        let a = prompter.ask(&ask).ok_or_else(VfsError::cancelled)?;
        pass = a.into_iter().next().unwrap_or_default();
    }
    Err(VfsError::new(Kind::Auth, "wrong passphrase").at(f.display()))
}

pub fn config(c: &Connection, o: &NetOptions, prompter: Arc<dyn Prompter>) -> VfsResult<Tls> {
    let identity = identity(c, &prompter)?;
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
        host: c.host.clone(),
        port: c.port(),
        file: o.trusted_certificates.clone(),
        accepted: parking_lot::Mutex::new(accepted),
        prompter,
    });
    let config = |versions| {
        let c = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(|e| VfsError::io(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(v.clone());
        match &identity {
            None => Ok(c.with_no_client_auth()),
            Some((certs, key)) => c
                .with_client_auth_cert(certs.clone(), key.clone_key())
                .map_err(|e| VfsError::new(Kind::InvalidInput, format!("the certificate: {e}"))),
        }
    };
    Ok(Tls { any: config(rustls::ALL_VERSIONS)?, old: config(&[&rustls::version::TLS12])? })
}
