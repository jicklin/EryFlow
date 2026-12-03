use crate::config::atomic_write;
use anyhow::{Context, Result};
use rustls::{
    DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::BufReader,
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct Identity {
    pub path: PathBuf,
    pub pin: String,
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}
impl Identity {
    pub fn for_listener(&self) -> Self {
        Self {
            path: self.path.clone(),
            pin: self.pin.clone(),
            cert: self.cert.clone(),
            key: self.key.clone_key(),
        }
    }
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("identity.pem");
        if !path.exists() {
            let key = rcgen::KeyPair::generate()?;
            let cert = rcgen::CertificateParams::new(vec!["eryflow.local".to_owned()])?
                .self_signed(&key)?;
            atomic_write(
                &path,
                format!("{}{}", cert.pem(), key.serialize_pem()).as_bytes(),
            )?;
        }
        let bytes = fs::read(&path)?;
        let cert = rustls_pemfile::certs(&mut BufReader::new(bytes.as_slice()))
            .next()
            .transpose()?
            .context("设备证书不存在")?;
        let key = rustls_pemfile::private_key(&mut BufReader::new(bytes.as_slice()))?
            .context("设备私钥不存在")?;
        Ok(Self {
            pin: fingerprint(&cert),
            path,
            cert,
            key,
        })
    }

    pub fn server(&self, pins: HashSet<String>) -> Result<rustls::ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Ok(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_client_cert_verifier(Arc::new(Pins {
                    pins,
                    algorithms: provider.signature_verification_algorithms,
                }))
                .with_single_cert(vec![self.cert.clone()], self.key.clone_key())?,
        )
    }

    pub fn client(&self, pin: String) -> Result<rustls::ClientConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Ok(
            rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pins {
                    pins: HashSet::from([pin]),
                    algorithms: provider.signature_verification_algorithms,
                }))
                .with_client_auth_cert(vec![self.cert.clone()], self.key.clone_key())?,
        )
    }
}

pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    hex::encode(Sha256::digest(cert.as_ref()))
}

#[derive(Debug)]
struct Pins {
    pins: HashSet<String>,
    algorithms: WebPkiSupportedAlgorithms,
}
impl Pins {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        if self.pins.contains(&fingerprint(cert)) {
            Ok(())
        } else {
            Err(Error::General("设备证书未配对或指纹不匹配".into()))
        }
    }
}

macro_rules! signatures {
    () => {
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            verify_tls12_signature(message, cert, signature, &self.algorithms)
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            verify_tls13_signature(message, cert, signature, &self.algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.algorithms.supported_schemes()
        }
    };
}
impl ServerCertVerifier for Pins {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(cert)?;
        Ok(ServerCertVerified::assertion())
    }
    signatures!();
}
impl ClientCertVerifier for Pins {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(cert)?;
        Ok(ClientCertVerified::assertion())
    }
    signatures!();
}
