use core::{iter, num::NonZero};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use itertools::Itertools;
use russh::Preferred;
use russh::keys::ssh_key::known_hosts::{HostPatterns, KnownHosts, Marker};
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{Algorithm, Certificate, HashAlg, PublicKey, PublicKeyOrCertificate, ssh_key};
use sha1::Sha1;
use tokio::task::spawn_blocking;

use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub enum Trust {
    Keys(HostKeys),
    Recorded(PublicKey),
    #[default]
    Known,
    Unknown,
    Created,
}

impl Trust {
    pub(crate) async fn resolve(&self, files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<HostKeys, SshError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let reading = spawn_blocking(move || {
            let exact = match port.get() {
                22 => host.to_string(),
                port => format!("[{host}]:{port}"),
            };
            let entries = files.iter().map(|path| read_known_hosts(path)).flatten_ok();
            entries.filter_ok(|entry| entry.names(&exact) || entry.marker.is_some() && entry.names(&host)).collect::<Result<Vec<_>, _>>()
        });
        let mut entries = reading.await.map_err(io::Error::from)??;
        let mut keys_marked = |marker: Option<Marker>| -> (Vec<PublicKey>, Vec<SshError>) { entries.extract_if(.., |entry| entry.marker == marker).map(|entry| entry.key).partition_result() };
        let (revoked, unread) = keys_marked(Some(Marker::Revoked));
        unread.into_iter().next().map_or(Ok(()), Err)?;
        let [(keys, unread_keys), (authorities, unread_authorities)] = [None, Some(Marker::CertAuthority)].map(keys_marked);
        let known = HostKeys { keys, authorities, revoked };
        match self {
            Self::Keys(host_keys) => Ok(HostKeys { revoked: [host_keys.revoked.as_slice(), &known.revoked].concat(), ..host_keys.clone() }),
            Self::Recorded(key) if !known.revokes(key.key_data()) => Ok(HostKeys { keys: vec![key.clone()], revoked: known.revoked, .. }),
            Self::Recorded(_) | Self::Known | Self::Unknown => iter::chain(unread_keys, unread_authorities).next().filter(|_| known.is_empty()).map_or(Ok(known), Err),
            Self::Created => Ok(HostKeys { keys: Vec::new(), authorities: Vec::new(), ..known }),
        }
    }

    pub(crate) const fn accepts_any(&self, host_keys: &HostKeys) -> bool { matches!(self, Self::Unknown | Self::Created) && host_keys.is_empty() }

    pub(crate) fn verify(&self, host_keys: &HostKeys, host: &str, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let (key, certificate) = (presented.public_key(), presented.certificate());
        let is_revoked = |key: &&KeyData| host_keys.revokes(key);
        let revoked = iter::chain([key.key_data()], certificate.map(Certificate::signature_key)).find(is_revoked);
        let recorded = if let Self::Recorded(recorded) = self { Some(recorded.key_data()) } else { None };
        let certified = certificate.map(|certificate| host_keys.validate_certificate(host, certificate));
        let is_trusted = self.accepts_any(host_keys) || matches!(certified, Some(Ok(()))) || host_keys.keys.iter().any(|known| known.key_data() == key.key_data());
        (is_trusted && revoked.is_none()).ok_or_else(|| SshError::HostKey {
            host: host.to_owned(),
            presented: Box::new(key.fingerprint(HashAlg::Sha256)),
            revoked: revoked.or(recorded.filter(is_revoked)).map(|candidate| Box::new(candidate.fingerprint(HashAlg::Sha256))),
            source: certified.and_then(Result::err).map(Box::new),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct HostKeys {
    pub keys: Vec<PublicKey> = Vec::new(),
    pub authorities: Vec<PublicKey> = Vec::new(),
    pub revoked: Vec<PublicKey> = Vec::new(),
}

impl HostKeys {
    pub async fn read(files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Self, SshError> { Trust::Known.resolve(files, host, port).await }

    #[must_use]
    pub fn revokes(&self, key: &KeyData) -> bool { self.revoked.iter().any(|revoked| revoked.key_data() == key) }

    const fn is_empty(&self) -> bool { self.keys.is_empty() && self.authorities.is_empty() }

    pub(crate) fn preferred(&self, preferred: Preferred) -> Preferred {
        let is_same = |known: &Algorithm, choice: &Algorithm| known == choice || matches!((known, choice), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }));
        let mut key = preferred.key.into_owned();
        key.sort_by_key(|choice| !self.keys.iter().any(|known| is_same(&known.algorithm(), choice)));
        let host_key_certificates = self.authorities.first().map_or_default(|_| key.clone());
        Preferred { key: key.into(), host_key_certificates: host_key_certificates.into(), ..preferred }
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
