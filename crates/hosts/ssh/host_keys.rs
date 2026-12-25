use core::num::NonZero;
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use hmac::{Hmac, KeyInit, Mac};
use russh::Preferred;
use russh::keys::ssh_key::certificate::CertType;
use russh::keys::ssh_key::known_hosts::{Entry, HostPatterns, KnownHosts, Marker};
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{Algorithm, HashAlg, PublicKey, PublicKeyOrCertificate};
use sha1::Sha1;
use tokio::task::spawn_blocking;

use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum HostKeyPolicy {
    AcceptNew,
    Known(Vec<PublicKey>),
    CertificateAuthority(Vec<PublicKey>),
    Revoked { keys: Vec<PublicKey>, otherwise: Box<Self> },
}

impl HostKeyPolicy {
    pub async fn known_hosts(files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>, unknown: Self) -> Result<Self, SshError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let reading = spawn_blocking(move || {
            let name = match port.get() {
                22 => host.to_ascii_lowercase(),
                port => format!("[{}]:{port}", host.to_ascii_lowercase()),
            };
            files.into_iter().map(|path| recorded(&path, &name).map_err(|source| SshError::KnownHosts { path, source })).collect::<Result<Vec<_>, _>>()
        });
        let entries = reading.await.map_err(io::Error::from)??.concat();
        let marked = |marker| entries.iter().filter(move |entry| entry.marker().copied() == marker).map(|entry| entry.public_key().clone()).collect::<Vec<_>>();
        let [keys, authorities, revoked] = [None, Some(Marker::CertAuthority), Some(Marker::Revoked)].map(marked);
        let trusted = match (keys.is_empty(), authorities.is_empty()) {
            (false, _) => Self::Known(keys),
            (true, false) => Self::CertificateAuthority(authorities),
            (true, true) => unknown,
        };
        Ok(if revoked.is_empty() { trusted } else { Self::Revoked { keys: revoked, otherwise: Box::new(trusted) } })
    }

    pub(crate) fn learned(self, key: &PublicKey) -> Self {
        match self {
            Self::AcceptNew => Self::Known(vec![key.clone()]),
            Self::Revoked { keys, otherwise } => Self::Revoked { keys, otherwise: Box::new(otherwise.learned(key)) },
            stated @ (Self::Known(_) | Self::CertificateAuthority(_)) => stated,
        }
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
            Self::CertificateAuthority(_) if preferred.host_key_certificates.is_empty() => preferred.host_key_certificates.clone_from(&preferred.key),
            Self::CertificateAuthority(_) => (),
            Self::AcceptNew => preferred.host_key_certificates = Cow::Borrowed(&[]),
            Self::Revoked { otherwise, .. } => return otherwise.preferred(preferred),
        }
        preferred
    }

    pub(crate) fn verify(&self, host: &str, seen: &OnceLock<PublicKey>, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let refused = |source| SshError::HostIdentity { host: host.to_owned(), source };
        let accepted = match (self, presented) {
            (Self::Revoked { keys, otherwise }, _) => {
                let stated: &[&KeyData] = match presented {
                    PublicKeyOrCertificate::PublicKey { key, .. } => &[key.key_data()],
                    PublicKeyOrCertificate::Certificate(certificate) => &[certificate.public_key(), certificate.signature_key()],
                };
                let revoked = keys.iter().any(|key| stated.contains(&key.key_data()));
                return if revoked { Err(refused(None)) } else { otherwise.verify(host, seen, presented) };
            }
            (Self::CertificateAuthority(authorities), PublicKeyOrCertificate::Certificate(certificate)) => {
                let valid = certificate.cert_type() == CertType::Host
                    && certificate.critical_options().is_empty()
                    && (certificate.valid_principals().is_empty() || certificate.valid_principals().iter().any(|principal| principal.eq_ignore_ascii_case(host)));
                valid.ok_or_else(|| refused(None))?;
                certificate.validate(&authorities.iter().map(|authority| authority.fingerprint(HashAlg::Sha256)).collect::<Vec<_>>()).map_err(|source| refused(Some(Box::new(source))))?;
                certificate.public_key()
            }
            (Self::Known(_) | Self::AcceptNew, PublicKeyOrCertificate::PublicKey { key, .. }) => key.key_data(),
            (Self::CertificateAuthority(_), PublicKeyOrCertificate::PublicKey { .. }) | (Self::Known(_) | Self::AcceptNew, PublicKeyOrCertificate::Certificate(_)) => return Err(refused(None)),
        };
        let expected = match self {
            Self::Known(keys) => Some(keys.as_slice()),
            Self::AcceptNew => seen.get().map(core::slice::from_ref),
            Self::CertificateAuthority(_) | Self::Revoked { .. } => None,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recorded(path: &Path, name: &str) -> io::Result<Vec<Entry>> {
    let written = fs_err::read(path).or_else(|absent| (absent.kind() == ErrorKind::NotFound).then(Vec::new).ok_or(absent))?;
    let written = String::from_utf8_lossy_owned(written);
    let read = KnownHosts::new(&written).filter_map(|entry| entry.inspect_err(|error| tracing::warn!(path = %path.display(), %error, "skipped a line of known hosts")).ok());
    Ok(read.filter(|entry| is_named(entry.host_patterns(), name)).collect())
}

fn is_named(patterns: &HostPatterns, name: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => Hmac::<Sha1>::new_from_slice(salt).is_ok_and(|keyed| keyed.chain_update(name).verify_slice(hash).is_ok()),
        HostPatterns::Patterns(patterns) => {
            let matching = patterns.iter().map(|pattern| pattern.strip_prefix('!').map_or((true, pattern.as_str()), |pattern| (false, pattern)));
            let accepted = matching.filter(|(_, pattern)| is_match(pattern.as_bytes(), name.as_bytes())).map(|(accepted, _)| accepted).collect::<Vec<_>>();
            !accepted.is_empty() && accepted.into_iter().all(|accepted| accepted)
        }
    }
}

fn is_match(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([b'*', rest @ ..], _) => is_match(rest, name) || matches!(name, [_, after @ ..] if is_match(pattern, after)),
        ([b'?', rest @ ..], [_, after @ ..]) => is_match(rest, after),
        ([wanted, rest @ ..], [found, after @ ..]) if wanted.eq_ignore_ascii_case(found) => is_match(rest, after),
        (pattern, name) => pattern.is_empty() && name.is_empty(),
    }
}
