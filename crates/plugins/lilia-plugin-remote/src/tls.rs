use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use sha2::{Digest, Sha256};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::version::TLS13;
use uuid::Uuid;

use crate::protocol::RemoteError;
use crate::store::{encode_hex, write_private_file};

/// Certificate and private key file inside `$LILIA_HOME/remote/`.
///
/// Both live in one file so a crash can never leave a certificate paired with the wrong key.
pub const TLS_IDENTITY_FILE_NAME: &str = "bridge-identity.pem";

/// Self-signed certificate paired devices pin by fingerprint.
///
/// The certificate deliberately names no address: the PC's LAN address changes, and the pinned
/// fingerprint, not the host name, identifies the PC.
pub(crate) struct BridgeTlsIdentity {
    fingerprint: String,
    server_config: Arc<ServerConfig>,
}

impl fmt::Debug for BridgeTlsIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeTlsIdentity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl BridgeTlsIdentity {
    /// Loads the persisted identity from `dir`, generating one when it is absent or unusable.
    ///
    /// Replacing an unusable file makes pinned clients refuse the new certificate until they pair
    /// again, so a damaged identity never weakens an existing pairing.
    pub(crate) fn load_or_create(dir: &Path) -> Result<Self, RemoteError> {
        let path = dir.join(TLS_IDENTITY_FILE_NAME);
        let replace_existing = match fs::read(&path) {
            Ok(pem) => match Self::from_pem(&pem) {
                Ok(identity) => {
                    restrict_to_owner(&path)?;
                    return Ok(identity);
                }
                Err(_) => true,
            },
            Err(err) if err.kind() == ErrorKind::NotFound => false,
            Err(err) => return Err(io_error("read", &path, &err)),
        };

        let pem = generate_pem()?;
        let identity = Self::from_pem(pem.as_bytes())?;
        fs::create_dir_all(dir).map_err(|err| io_error("create", dir, &err))?;
        let temp_path = dir.join(format!("{TLS_IDENTITY_FILE_NAME}.tmp.{}", Uuid::new_v4()));
        let written = write_private_file(&temp_path, pem.as_bytes()).and_then(|()| {
            if replace_existing {
                fs::rename(&temp_path, &path)
            } else {
                // Linking fails if another process won the race, whose identity we then adopt.
                match fs::hard_link(&temp_path, &path) {
                    Err(err) if err.kind() != ErrorKind::AlreadyExists => {
                        fs::rename(&temp_path, &path)
                    }
                    linked => linked,
                }
            }
        });
        let _ = fs::remove_file(&temp_path);
        match written {
            Ok(()) => Ok(identity),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                let pem = fs::read(&path).map_err(|err| io_error("read", &path, &err))?;
                Self::from_pem(&pem)
            }
            Err(err) => Err(io_error("write", &path, &err)),
        }
    }

    fn from_pem(pem: &[u8]) -> Result<Self, RemoteError> {
        let invalid =
            |err: &dyn fmt::Display| RemoteError::internal(format!("bridge TLS identity: {err}"));
        let certificate = CertificateDer::from_pem_slice(pem).map_err(|err| invalid(&err))?;
        let key = PrivateKeyDer::from_pem_slice(pem).map_err(|err| invalid(&err))?;
        let fingerprint = certificate_fingerprint(&certificate);
        let server_config =
            ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_protocol_versions(&[&TLS13])
                .map_err(|err| invalid(&err))?
                .with_no_client_auth()
                .with_single_cert(vec![certificate], key)
                .map_err(|err| invalid(&err))?;
        Ok(Self {
            fingerprint,
            server_config: Arc::new(server_config),
        })
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn server_config(&self) -> Arc<ServerConfig> {
        Arc::clone(&self.server_config)
    }
}

/// Lowercase hex SHA-256 over a DER-encoded certificate, as carried by pairing links.
pub fn certificate_fingerprint(der: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(der).into();
    encode_hex(&digest)
}

fn generate_pem() -> Result<String, RemoteError> {
    let failed =
        |err: rcgen::Error| RemoteError::internal(format!("generate bridge certificate: {err}"));
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(failed)?;
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(failed)?;
    params
        .distinguished_name
        .push(DnType::CommonName, "LiliaCode");
    let certificate = params.self_signed(&key).map_err(failed)?;
    Ok(format!(
        "{}{}",
        pem_block("CERTIFICATE", certificate.der()),
        pem_block("PRIVATE KEY", &key.serialize_der())
    ))
}

fn pem_block(label: &str, der: &[u8]) -> String {
    let encoded = BASE64.encode(der);
    let mut block = format!("-----BEGIN {label}-----\n");
    for start in (0..encoded.len()).step_by(64) {
        block.push_str(&encoded[start..encoded.len().min(start + 64)]);
        block.push('\n');
    }
    block.push_str(&format!("-----END {label}-----\n"));
    block
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<(), RemoteError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map_err(|err| io_error("inspect", path, &err))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|err| io_error("protect", path, &err))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> Result<(), RemoteError> {
    Ok(())
}

fn io_error(action: &str, path: &Path, err: &std::io::Error) -> RemoteError {
    RemoteError::internal(format!("failed to {action} `{}`: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_stable_across_reopen_and_damage_yields_a_different_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = BridgeTlsIdentity::load_or_create(dir.path()).expect("create");
        let reopened = BridgeTlsIdentity::load_or_create(dir.path()).expect("reopen");
        assert_eq!(first.fingerprint(), reopened.fingerprint());
        assert_eq!(first.fingerprint().len(), 64);
        assert_eq!(
            fs::read_dir(dir.path()).expect("list").count(),
            1,
            "no temporary private key may be left behind"
        );

        fs::write(dir.path().join(TLS_IDENTITY_FILE_NAME), "truncated").expect("damage");
        let replaced = BridgeTlsIdentity::load_or_create(dir.path()).expect("replace");
        assert_ne!(first.fingerprint(), replaced.fingerprint());
        let reopened = BridgeTlsIdentity::load_or_create(dir.path()).expect("reopen");
        assert_eq!(replaced.fingerprint(), reopened.fingerprint());
    }

    #[cfg(unix)]
    #[test]
    fn private_key_is_readable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(TLS_IDENTITY_FILE_NAME);
        let mode = || fs::metadata(&path).expect("stat").permissions().mode() & 0o777;

        BridgeTlsIdentity::load_or_create(dir.path()).expect("create");
        assert_eq!(mode(), 0o600);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("loosen");
        BridgeTlsIdentity::load_or_create(dir.path()).expect("reopen");
        assert_eq!(mode(), 0o600);
    }
}
