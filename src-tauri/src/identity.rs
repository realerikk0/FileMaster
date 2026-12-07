//! Persistent self-signed endpoint identities. Connections are encrypted and
//! tasks stay bound to the certificate observed when their endpoint was selected.
use crate::model::IdentityInfo;
use anyhow::{Context, Result};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    certificate: Vec<u8>,
    private_key: Vec<u8>,
}

pub struct Identity {
    pub device_id: String,
    pub cert_der: Vec<u8>,
    key_der: Vec<u8>,
}

pub fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Identity {
    pub fn load_or_create(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        let path = root.join("identity.json");
        let stored: StoredIdentity = if path.exists() {
            serde_json::from_slice(&std::fs::read(&path)?)
                .context("设备证书损坏，请从备份恢复；不会自动更换设备身份")?
        } else {
            let generated = rcgen::generate_simple_self_signed(vec!["filemaster.local".into()])?;
            let stored = StoredIdentity {
                certificate: generated.cert.der().to_vec(),
                private_key: generated.key_pair.serialize_der(),
            };
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&path).context("创建设备身份失败")?;
            file.write_all(&serde_json::to_vec(&stored)?)?;
            file.sync_all()?;
            stored
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        let identity = Self {
            device_id: fingerprint(&stored.certificate),
            cert_der: stored.certificate,
            key_der: stored.private_key,
        };
        // Also reject a persisted certificate/private-key mismatch immediately.
        identity.server_config()?;
        Ok(identity)
    }

    pub fn info(&self) -> IdentityInfo {
        IdentityInfo {
            device_id: self.device_id.clone(),
            fingerprint: self.device_id.clone(),
        }
    }
    fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key_der.clone()).into()
    }
    pub fn server_config(&self) -> Result<rustls::ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(Arc::new(DeviceClientVerifier { provider }))
            .with_single_cert(
                vec![CertificateDer::from(self.cert_der.clone())],
                self.key(),
            )?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    }
    pub fn client_config(
        &self,
        expected: Option<String>,
        observed: Arc<Mutex<Option<String>>>,
    ) -> Result<rustls::ClientConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(DeviceServerVerifier {
                expected,
                observed,
                provider,
            }))
            .with_client_auth_cert(
                vec![CertificateDer::from(self.cert_der.clone())],
                self.key(),
            )?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    }
}

/// Initial connections accept a self-signed leaf while verifying private-key
/// ownership. Requests for a selected endpoint or existing task pin that leaf.
#[derive(Debug)]
struct DeviceServerVerifier {
    expected: Option<String>,
    observed: Arc<Mutex<Option<String>>>,
    provider: Arc<CryptoProvider>,
}
impl ServerCertVerifier for DeviceServerVerifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let id = fingerprint(cert.as_ref());
        if self.expected.as_ref().is_some_and(|pin| pin != &id) {
            return Err(Error::General(
                "对方证书身份发生变化，不能继续此任务；请重新连接并新建传输".into(),
            ));
        }
        *self
            .observed
            .lock()
            .map_err(|_| Error::General("identity lock".into()))? = Some(id);
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Request identity comes exclusively from this authenticated certificate.
/// Task ownership is checked on every request, including reused connections.
/// Client certificates are always mandatory.
#[derive(Debug)]
struct DeviceClientVerifier {
    provider: Arc<CryptoProvider>,
}
impl ClientCertVerifier for DeviceClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_survives_restart_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let a = Identity::load_or_create(dir.path()).unwrap();
        let b = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(a.device_id, b.device_id);
        assert_eq!(a.cert_der, b.cert_der);
        assert_eq!(a.device_id.len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.path().join("identity.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    #[test]
    fn corrupt_identity_does_not_silently_rotate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("identity.json"), b"broken").unwrap();
        assert!(Identity::load_or_create(dir.path()).is_err());
    }
}
