use core::num::NonZero;
use core::{iter, slice};
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use hmac::{Hmac, KeyInit, Mac};
use russh::Preferred;
use russh::keys::ssh_key::known_hosts::{Entry, HostPatterns, KnownHosts, Marker};
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{Algorithm, Certificate, HashAlg, PublicKey, PublicKeyOrCertificate, ssh_key};
use sha1::Sha1;
use tokio::task::spawn_blocking;

use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct HostKeyPolicy {
    pub keys: Vec<PublicKey> = Vec::new(),
    pub authorities: Vec<PublicKey> = Vec::new(),
    pub revoked: Vec<PublicKey> = Vec::new(),
    pub accepts_new: bool = false,
}

impl HostKeyPolicy {
    pub async fn with_known_hosts(self, files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Self, SshError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let reading = spawn_blocking(move || {
            let entries = files.into_iter().map(|path| recorded(&path).map_err(|source| SshError::KnownHosts { path, source })).collect::<Result<Vec<_>, _>>()?.concat();
            let exact = match port.get() {
                22 => host.to_string(),
                port => format!("[{host}]:{port}"),
            };
            let named = |marker: Option<Marker>, name: &str| {
                let marked = entries.iter().filter(|entry| entry.marker().copied() == marker && is_named(entry.host_patterns(), name));
                marked.map(|entry| entry.public_key().clone()).collect::<Vec<_>>()
            };
            let found = |marker, is_final: bool| Some(named(marker, &exact)).filter(|keys| is_final || !keys.is_empty()).unwrap_or_else(|| named(marker, &host));
            let (keys, authorities) = (found(None, self.accepts_new), found(Some(Marker::CertAuthority), false));
            let revoked = [exact.as_str(), host.as_ref()].map(|name| named(Some(Marker::Revoked), name)).concat();
            Ok(Self { keys: [self.keys, keys].concat(), authorities: [self.authorities, authorities].concat(), revoked: [self.revoked, revoked].concat(), ..self })
        });
        reading.await.map_err(io::Error::from)?
    }

    const fn accepts_any(&self) -> bool { self.accepts_new && self.keys.is_empty() && self.authorities.is_empty() }

    pub(crate) fn learned(self, key: &PublicKey) -> Self {
        let first = self.accepts_any().then(|| key.clone());
        Self { keys: iter::chain(first, self.keys).collect(), ..self }
    }

    pub(crate) fn preferred(&self, preferred: Preferred) -> Preferred {
        let is_same = |known: &Algorithm, choice: &Algorithm| known == choice || matches!((known, choice), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }));
        let (mut choices, others): (Vec<_>, Vec<_>) = preferred.key.iter().cloned().partition(|choice| self.keys.iter().any(|key| is_same(&key.algorithm(), choice)));
        choices.extend(others);
        Preferred {
            key: Cow::Owned(choices),
            host_key_certificates: match (self.authorities.is_empty(), preferred.host_key_certificates.is_empty()) {
                (true, _) => Cow::Borrowed(&[]),
                (false, true) => preferred.key,
                (false, false) => preferred.host_key_certificates,
            },
            ..preferred
        }
    }

    pub(crate) fn verify(&self, host: &str, seen: &OnceLock<PublicKey>, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let refused = |source: Option<ssh_key::Error>| SshError::HostIdentity { host: host.to_owned(), source: source.map(Box::new) };
        let (key, certificate) = match presented {
            PublicKeyOrCertificate::PublicKey { key, .. } => (key.key_data(), None),
            PublicKeyOrCertificate::Certificate(certificate) => (certificate.public_key(), Some(certificate)),
        };
        let among = |keys: &[PublicKey], stated: &KeyData| keys.iter().any(|held| held.key_data() == stated);
        let is_revoked = iter::chain([key], certificate.map(Certificate::signature_key)).any(|stated| among(&self.revoked, stated));
        (!is_revoked).ok_or_else(|| refused(None))?;
        let known = match self.keys.as_slice() {
            [] if self.accepts_any() => seen.get().map_or_default(slice::from_ref),
            keys => keys,
        };
        let certified = certificate.map(|certificate| self.certified(host, certificate));
        let is_trusted = matches!(certified, Some(Ok(()))) || among(known, key) || self.accepts_any() && known.is_empty();
        is_trusted.ok_or_else(|| match known {
            [] => refused(certified.and_then(Result::err)),
            stated =>
                SshError::HostKey { host: host.to_owned(), expected: stated.iter().map(|held| held.fingerprint(HashAlg::Sha256)).collect(), presented: Box::new(key.fingerprint(HashAlg::Sha256)) },
        })?;
        seen.get_or_init(|| PublicKey::new(key.clone(), ""));
        Ok(())
    }

    fn certified(&self, host: &str, certificate: &Certificate) -> Result<(), ssh_key::Error> {
        certificate.validate(&self.authorities.iter().map(|authority| authority.fingerprint(HashAlg::Sha256)).collect::<Vec<_>>())?;
        let names_host = certificate.valid_principals().iter().any(|principal| is_match(principal, host));
        (names_host && certificate.critical_options().is_empty()).ok_or(ssh_key::Error::CertificateValidation)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recorded(path: &Path) -> io::Result<Vec<Entry>> {
    let written = fs_err::read(path).or_else(|absent| (absent.kind() == ErrorKind::NotFound).then(Vec::new).ok_or(absent))?;
    let written = String::from_utf8_lossy_owned(written);
    Ok(KnownHosts::new(&written).filter_map(|entry| entry.inspect_err(|error| tracing::warn!(path = %path.display(), %error, "skipped a line of known hosts")).ok()).collect())
}

fn is_named(patterns: &HostPatterns, name: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => Hmac::<Sha1>::new_from_slice(salt).is_ok_and(|keyed| keyed.chain_update(name.to_ascii_lowercase()).verify_slice(hash).is_ok()),
        HostPatterns::Patterns(patterns) => {
            let is_excluded = patterns.iter().filter_map(|pattern| pattern.strip_prefix('!')).any(|pattern| is_match(pattern, name));
            !is_excluded && patterns.iter().any(|pattern| !pattern.starts_with('!') && is_match(pattern, name))
        }
    }
}

fn is_match(pattern: &str, name: &str) -> bool {
    let start = (0..=name.len()).map(|read| read == 0).collect::<Vec<_>>();
    let reached = pattern.bytes().fold(start, |reached, wanted| match wanted {
        b'*' => reached
            .iter()
            .scan(false, |any, &here| {
                *any |= here;
                Some(*any)
            })
            .collect(),
        wanted => iter::chain([false], reached.iter().zip(name.bytes()).map(|(&here, found)| here && (wanted == b'?' || wanted.eq_ignore_ascii_case(&found)))).collect(),
    });
    reached.last() == Some(&true)
}
