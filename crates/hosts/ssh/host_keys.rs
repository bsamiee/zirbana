use std::borrow::Cow;
use std::sync::OnceLock;

use russh::Preferred;
use russh::keys::ssh_key::certificate::CertType;
use russh::keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate};

use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum HostKeyPolicy {
    AcceptNew,
    Known(PublicKey),
    CertificateAuthority(PublicKey),
}

impl HostKeyPolicy {
    pub(crate) fn preferred(&self, mut preferred: Preferred) -> Preferred {
        match self {
            Self::Known(key) => {
                let algorithm = key.algorithm();
                preferred.host_key_certificates = Cow::Borrowed(&[]);
                let same = |choice: &&Algorithm| match (choice, &algorithm) {
                    (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }) => true,
                    (choice, algorithm) => *choice == algorithm,
                };
                preferred.key = Cow::Owned(preferred.key.iter().filter(same).cloned().collect());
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
            Self::Known(key) => Some(key),
            Self::AcceptNew => seen.get(),
            Self::CertificateAuthority(_) => None,
        };
        match expected {
            Some(known) if accepted != known.key_data() =>
                Err(SshError::HostKey { host: host.to_owned(), expected: Box::new(known.fingerprint(HashAlg::Sha256)), presented: Box::new(accepted.fingerprint(HashAlg::Sha256)) }),
            Some(_) | None => {
                seen.get_or_init(|| PublicKey::new(accepted.clone(), ""));
                Ok(())
            }
        }
    }
}
