use core::num::NonZero;
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use russh::Preferred;
use russh::keys::known_hosts::known_host_keys_path;
use russh::keys::ssh_key::certificate::CertType;
use russh::keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate};
use tokio::task::spawn_blocking;

use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum HostKeyPolicy {
    AcceptNew,
    Known(Vec<PublicKey>),
    CertificateAuthority(PublicKey),
}

impl HostKeyPolicy {
    pub async fn known_hosts(files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>, unknown: Self) -> Result<Self, SshError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let reading = spawn_blocking(move || {
            files.into_iter().try_fold(Vec::new(), |mut keys, path| {
                let read = match fs_err::File::open(&path) {
                    Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(keys),
                    opened => opened.map_err(russh::keys::Error::from).and_then(|_| known_host_keys_path(&host, port.get(), &path)),
                };
                keys.extend(read.map_err(|source| SshError::KnownHosts { path, source: Box::new(source) })?.into_iter().map(|(_, key)| key));
                Ok::<_, SshError>(keys)
            })
        });
        let keys = reading.await.map_err(io::Error::from)??;
        Ok(if keys.is_empty() { unknown } else { Self::Known(keys) })
    }

    pub(crate) fn preferred(&self, mut preferred: Preferred) -> Preferred {
        match self {
            Self::Known(keys) => {
                preferred.host_key_certificates = Cow::Borrowed(&[]);
                let same = |choice: &&Algorithm| {
                    keys.iter().any(|key| match (choice, key.algorithm()) {
                        (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }) => true,
                        (choice, algorithm) => **choice == algorithm,
                    })
                };
                if !keys.is_empty() {
                    preferred.key = Cow::Owned(preferred.key.iter().filter(same).cloned().collect());
                }
            }
            Self::CertificateAuthority(_) if preferred.host_key_certificates.is_empty() => preferred.host_key_certificates = preferred.key.clone(),
            Self::CertificateAuthority(_) => (),
            Self::AcceptNew => preferred.host_key_certificates = Cow::Borrowed(&[]),
        }
        preferred
    }

    pub(crate) fn verify(&self, host: &str, seen: &OnceLock<PublicKey>, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let refused = |source| SshError::HostIdentity { host: host.to_owned(), source };
        let accepted = match (self, presented) {
            (Self::CertificateAuthority(authority), PublicKeyOrCertificate::Certificate(certificate)) => {
                let valid = certificate.cert_type() == CertType::Host
                    && certificate.critical_options().is_empty()
                    && (certificate.valid_principals().is_empty() || certificate.valid_principals().iter().any(|principal| principal.eq_ignore_ascii_case(host)));
                valid.ok_or_else(|| refused(None))?;
                certificate.validate([&authority.fingerprint(HashAlg::Sha256)]).map_err(|source| refused(Some(Box::new(source))))?;
                certificate.public_key()
            }
            (Self::Known(_) | Self::AcceptNew, PublicKeyOrCertificate::PublicKey { key, .. }) => key.key_data(),
            (Self::CertificateAuthority(_), PublicKeyOrCertificate::PublicKey { .. }) | (Self::Known(_) | Self::AcceptNew, PublicKeyOrCertificate::Certificate(_)) => return Err(refused(None)),
        };
        let expected = match self {
            Self::Known(keys) => Some(keys.as_slice()),
            Self::AcceptNew => seen.get().map(core::slice::from_ref),
            Self::CertificateAuthority(_) => None,
        };
        expected.is_none_or(|keys| keys.iter().any(|key| key.key_data() == accepted)).ok_or_else(|| SshError::HostKey {
            host: host.to_owned(),
            expected: expected.into_iter().flatten().map(|key| key.fingerprint(HashAlg::Sha256)).collect(),
            presented: Box::new(accepted.fingerprint(HashAlg::Sha256)),
        })?;
        seen.get_or_init(|| PublicKey::new(accepted.clone(), ""));
        Ok(())
    }
}
