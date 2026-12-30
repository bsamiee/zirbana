use core::{iter, num::NonZero};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use itertools::Itertools;
use russh::Preferred;
use russh::keys::ssh_key::known_hosts::{HostPatterns, KnownHosts, Marker};
use russh::keys::{Algorithm, Certificate, HashAlg, PublicKey, PublicKeyOrCertificate, ssh_key};
use sha1::Sha1;
use tokio::task::spawn_blocking;

use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, derive_more::From)]
pub enum Trust {
    #[from]
    Keys(HostKeys),
    FirstUse {
        revoked: Vec<PublicKey>,
    },
}

impl Trust {
    pub(crate) fn succeeding(self, former: Option<Self>) -> Self {
        match (self, former) {
            (Self::FirstUse { revoked }, Some(Self::Keys(known))) => Self::Keys(HostKeys { revoked: [known.revoked, revoked].concat(), ..known }),
            (trust, _) => trust,
        }
    }

    pub(crate) fn preferred(&self, preferred: Preferred) -> Preferred {
        let is_same = |known: &Algorithm, choice: &Algorithm| known == choice || matches!((known, choice), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }));
        let (keys, authorities) = self.host_keys().map_or_default(|HostKeys { keys, authorities, .. }| (keys.as_slice(), authorities.as_slice()));
        let mut key = preferred.key.into_owned();
        key.sort_by_key(|choice| !keys.iter().any(|known| is_same(&known.algorithm(), choice)));
        let host_key_certificates = authorities.first().map_or_default(|_| key.clone());
        Preferred { key: key.into(), host_key_certificates: host_key_certificates.into(), ..preferred }
    }

    pub(crate) fn verify(&self, host: &str, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let (key, certificate, host_keys) = (presented.public_key(), presented.certificate(), self.host_keys());
        let certified = certificate.zip(host_keys).map(|(certificate, host_keys)| host_keys.validate_certificate(host, certificate));
        let is_trusted = host_keys.is_none_or(|HostKeys { keys, .. }| matches!(certified, Some(Ok(()))) || keys.iter().any(|known| known.key_data() == key.key_data()));
        let revoked = iter::chain([key.key_data()], certificate.map(Certificate::signature_key)).find(|key| self.revoked().iter().any(|revoked| revoked.key_data() == *key));
        (is_trusted && revoked.is_none()).ok_or_else(|| SshError::HostKey {
            host: host.to_owned(),
            presented: Box::new(key.fingerprint(HashAlg::Sha256)),
            revoked: revoked.map(|key| Box::new(key.fingerprint(HashAlg::Sha256))),
            source: certified.and_then(Result::err).map(Box::new),
        })
    }

    const fn host_keys(&self) -> Option<&HostKeys> {
        match self {
            Self::Keys(host_keys) => Some(host_keys),
            Self::FirstUse { .. } => None,
        }
    }

    fn revoked(&self) -> &[PublicKey] {
        let (Self::Keys(HostKeys { revoked, .. }) | Self::FirstUse { revoked }) = self;
        revoked
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostKeys {
    pub keys: Vec<PublicKey> = Vec::new(),
    pub authorities: Vec<PublicKey> = Vec::new(),
    pub revoked: Vec<PublicKey> = Vec::new(),
}

impl HostKeys {
    pub async fn read(files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Self, SshError> {
        let (known, unread) = Self::known(files.into_iter().collect(), host, port).await?;
        unread.map_or(Ok(known), Err)
    }

    pub async fn read_revoked(files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Vec<PublicKey>, SshError> {
        Ok(Self::known(files.into_iter().collect(), host, port).await?.0.revoked)
    }

    #[must_use]
    pub fn or_first_use(self) -> Trust {
        match self {
            Self { keys, authorities, revoked } if keys.is_empty() && authorities.is_empty() => Trust::FirstUse { revoked },
            known => Trust::Keys(known),
        }
    }

    async fn known(files: Vec<PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<(Self, Option<SshError>), SshError> {
        let reading = spawn_blocking(move || {
            let exact = match port.get() {
                22 => host.to_string(),
                port => format!("[{host}]:{port}"),
            };
            let entries = files.iter().map(|path| read_known_hosts(path)).flatten_ok();
            entries.filter_ok(|entry| entry.names(&exact) || entry.marker.is_some() && entry.names(&host)).collect::<Result<Vec<_>, _>>()
        });
        let mut entries = reading.await.map_err(io::Error::from)??;
        let marked = [None, Some(Marker::CertAuthority), Some(Marker::Revoked)]
            .map(|marker| -> (Vec<PublicKey>, Vec<SshError>) { entries.extract_if(.., |entry| entry.marker == marker).map(|entry| entry.key).partition_result() });
        let [(keys, unread_keys), (authorities, unread_authorities), (revoked, unread_revocations)] = marked;
        unread_revocations.into_iter().next().map_or(Ok(()), Err)?;
        let unread = iter::chain(unread_keys, unread_authorities).next().filter(|_| keys.is_empty() && authorities.is_empty());
        Ok((Self { keys, authorities, revoked }, unread))
    }

    fn validate_certificate(&self, host: &str, certificate: &Certificate) -> Result<(), ssh_key::Error> {
        certificate.validate(&self.authorities.iter().map(|authority| authority.fingerprint(HashAlg::Sha256)).collect::<Vec<_>>())?;
        let names_host = certificate.valid_principals().iter().any(|principal| matches_host_pattern(principal.as_bytes(), host.as_bytes()));
        (names_host && certificate.critical_options().is_empty()).ok_or(ssh_key::Error::CertificateValidation)
    }
}

struct KnownHost {
    marker: Option<Marker>,
    patterns: Option<HostPatterns>,
    key: Result<PublicKey, SshError>,
}

impl KnownHost {
    fn names(&self, name: &str) -> bool { self.patterns.as_ref().is_none_or(|patterns| matches_host_patterns(patterns, name)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read_known_hosts(path: &Path) -> Result<Vec<KnownHost>, SshError> {
    let read = fs_err::read(path).or_else(|error| (error.kind() == ErrorKind::NotFound).then(Vec::new).ok_or(error));
    let content = read.map(String::from_utf8_lossy_owned).map_err(|source| SshError::KnownHosts { path: path.to_owned(), source })?;
    let entries = content.lines().zip(1_usize..).filter_map(|(text, line)| {
        let entry = KnownHosts::new(text).next()?;
        let mut fields = text.split_whitespace().peekable();
        let marker = fields.next_if(|field| field.starts_with('@')).map(|marker| marker.parse().unwrap_or(Marker::Revoked));
        let patterns = fields.next().and_then(|field| field.parse::<HostPatterns>().ok().filter(|patterns| patterns.to_string() == field));
        let key = entry.and_then(|entry| patterns.is_some().then(|| PublicKey::from(entry)).ok_or(ssh_key::Error::FormatEncoding));
        let key = key.inspect_err(|error| tracing::warn!(path = %path.display(), line, %error, "could not read a line of known hosts"));
        Some(KnownHost { marker, patterns, key: key.map_err(|source| SshError::KnownHostsLine { path: path.to_owned(), line, source: Box::new(source) }) })
    });
    Ok(entries.collect())
}

fn matches_host_patterns(patterns: &HostPatterns, name: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => Hmac::<Sha1>::new_from_slice(salt).is_ok_and(|keyed| keyed.chain_update(name.to_ascii_lowercase()).verify_slice(hash).is_ok()),
        HostPatterns::Patterns(patterns) => {
            let matches = |pattern: &str| matches_host_pattern(pattern.as_bytes(), name.as_bytes());
            patterns.iter().any(|pattern| matches(pattern)) && !patterns.iter().filter_map(|pattern| pattern.strip_prefix('!')).any(matches)
        }
    }
}

fn matches_host_pattern(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', rest @ ..], _) => matches_host_pattern(rest, name) || name.split_first().is_some_and(|(_, left)| matches_host_pattern(pattern, left)),
        ([expected, rest @ ..], [byte, left @ ..]) => (*expected == b'?' || expected.eq_ignore_ascii_case(byte)) && matches_host_pattern(rest, left),
        _ => false,
    }
}
