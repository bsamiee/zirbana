use core::{error::Error, iter, num::NonZero};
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

#[derive(Clone, Debug, Default)]
pub struct HostKeys {
    pub keys: Vec<PublicKey> = Vec::new(),
    pub authorities: Vec<PublicKey> = Vec::new(),
    pub revoked: Vec<PublicKey> = Vec::new(),
    pub unreadable: Option<Arc<SshError>> = None,
    pub accept_new: bool = false,
}

impl From<PublicKey> for HostKeys {
    fn from(key: PublicKey) -> Self { Self { keys: vec![key], .. } }
}

impl HostKeys {
    pub async fn read(files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Self, SshError> {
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
        let marked = [None, Some(Marker::CertAuthority), Some(Marker::Revoked)]
            .map(|marker| -> (Vec<PublicKey>, Vec<SshError>) { entries.extract_if(.., |entry| entry.marker == marker).map(|entry| entry.key).partition_result() });
        let [(keys, unread_keys), (authorities, unread_authorities), (revoked, unread_revocations)] = marked;
        unread_revocations.into_iter().next().map_or(Ok(()), Err)?;
        Ok(Self { keys, authorities, revoked, unreadable: iter::chain(unread_keys, unread_authorities).next().map(Arc::new), .. })
    }

    const fn accepts_new(&self) -> bool { self.accept_new && self.unreadable.is_none() && self.keys.is_empty() && self.authorities.is_empty() }

    pub(crate) fn succeeding(self, former: Self) -> Self {
        let Self { keys, authorities, revoked, .. } = if self.accepts_new() { former } else { Self::default() };
        Self { keys: [keys, self.keys].concat(), authorities: [authorities, self.authorities].concat(), revoked: [revoked, self.revoked].concat(), ..self }
    }

    pub(crate) fn preferred(&self, preferred: Preferred) -> Preferred {
        let is_same = |known: &Algorithm, choice: &Algorithm| known == choice || matches!((known, choice), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }));
        let mut key = preferred.key.into_owned();
        key.sort_by_key(|choice| !self.keys.iter().any(|known| is_same(&known.algorithm(), choice)));
        let host_key_certificates = self.authorities.first().map_or_default(|_| key.clone());
        Preferred { key: key.into(), host_key_certificates: host_key_certificates.into(), ..preferred }
    }

    pub(crate) fn verify(&self, host: &str, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let (key, certificate) = (presented.public_key(), presented.certificate());
        let certified = certificate.map(|certificate| self.validate_certificate(host, certificate));
        let is_trusted = self.accepts_new() || matches!(certified, Some(Ok(()))) || self.keys.iter().any(|known| known.key_data() == key.key_data());
        let revoked = iter::chain([key.key_data()], certificate.map(Certificate::signature_key)).find(|key| self.revoked.iter().any(|revoked| revoked.key_data() == *key));
        (is_trusted && revoked.is_none()).ok_or_else(|| {
            let invalid = certified.and_then(Result::err).map(|error| -> Arc<dyn Error + Send + Sync> { Arc::new(error) });
            SshError::HostKey {
                host: host.to_owned(),
                presented: Box::new(key.fingerprint(HashAlg::Sha256)),
                revoked: revoked.map(|key| Box::new(key.fingerprint(HashAlg::Sha256))),
                source: invalid.or_else(|| Some(self.unreadable.clone()?)),
            }
        })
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
    let content = fs_err::read(path).or_else(|error| (error.kind() == ErrorKind::NotFound).then(Vec::new).ok_or(error)).map(String::from_utf8_lossy_owned)?;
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
