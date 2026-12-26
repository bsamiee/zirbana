use core::{iter, num::NonZero};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use russh::Preferred;
use russh::keys::ssh_key::known_hosts::{HostPatterns, KnownHosts, Marker};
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
    pub async fn with_known_hosts(mut self, files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Self, SshError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let reading = spawn_blocking(move || {
            let mut lines = files.iter().map(|path| read_known_hosts(path)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Vec<_>>();
            let exact = match port.get() {
                22 => host.to_string(),
                port => format!("[{host}]:{port}"),
            };
            let mut matching_keys = |marker: Option<Marker>, names: &[&str]| {
                lines
                    .extract_if(.., |(marked, hosts, _)| *marked == marker && hosts.as_ref().is_none_or(|hosts| names.iter().any(|name| matches_host_patterns(hosts, name))))
                    .map(|(.., key)| key)
                    .collect::<Vec<_>>()
            };
            self.revoked.extend(matching_keys(Some(Marker::Revoked), &[&exact, &host]).into_iter().collect::<Result<Vec<_>, _>>()?);
            let stated = [matching_keys(None, &[&exact]), matching_keys(Some(Marker::CertAuthority), &[&exact, &host])];
            let is_unknown = self.keys.is_empty() && self.authorities.is_empty() && stated.iter().flatten().all(Result::is_err);
            let [keys, authorities] = stated.map(|keys| keys.into_iter().filter(|key| is_unknown || key.is_ok()).collect::<Result<Vec<_>, _>>());
            self.keys.extend(keys?);
            self.authorities.extend(authorities?);
            Ok(self)
        });
        reading.await.map_err(io::Error::from)?
    }

    #[must_use]
    pub fn revokes(&self, key: &KeyData) -> bool { self.revoked.iter().any(|revoked| revoked.key_data() == key) }

    pub(crate) const fn accepts_any(&self) -> bool { self.accepts_new && self.keys.is_empty() && self.authorities.is_empty() }

    pub(crate) fn preferred(&self, preferred: Preferred) -> Preferred {
        let is_same = |held: &Algorithm, choice: &Algorithm| held == choice || matches!((held, choice), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }));
        let mut key = preferred.key.into_owned();
        key.sort_by_key(|choice| !self.keys.iter().any(|held| is_same(&held.algorithm(), choice)));
        let certified = if self.authorities.is_empty() { Vec::new() } else { key.clone() };
        Preferred { key: key.into(), host_key_certificates: certified.into(), ..preferred }
    }

    pub(crate) fn verify(&self, host: &str, presented: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let (key, certificate) = (presented.public_key(), presented.certificate());
        let is_revoked = iter::chain([key.key_data()], certificate.map(Certificate::signature_key)).any(|stated| self.revokes(stated));
        let certified = certificate.map(|certificate| self.validate_certificate(host, certificate));
        let is_trusted = matches!(certified, Some(Ok(()))) || self.keys.iter().any(|held| held.key_data() == key.key_data()) || self.accepts_any();
        (is_trusted && !is_revoked).ok_or_else(|| SshError::HostKey {
            host: host.to_owned(),
            presented: Box::new(key.fingerprint(HashAlg::Sha256)),
            source: certified.and_then(Result::err).map(Box::new),
        })
    }

    fn validate_certificate(&self, host: &str, certificate: &Certificate) -> Result<(), ssh_key::Error> {
        certificate.validate(&self.authorities.iter().map(|authority| authority.fingerprint(HashAlg::Sha256)).collect::<Vec<_>>())?;
        let names_host = certificate.valid_principals().iter().any(|principal| matches_host_pattern(principal.as_bytes(), host.as_bytes()));
        (names_host && certificate.critical_options().is_empty()).ok_or(ssh_key::Error::CertificateValidation)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read_known_hosts(path: &Path) -> Result<Vec<(Option<Marker>, Option<HostPatterns>, Result<PublicKey, SshError>)>, SshError> {
    let read = fs_err::read(path).or_else(|absent| (absent.kind() == ErrorKind::NotFound).then(Vec::new).ok_or(absent));
    let written = read.map(String::from_utf8_lossy_owned).map_err(|source| SshError::KnownHosts { path: path.to_owned(), source })?;
    let lines = written.lines().zip(1_usize..).filter_map(|(text, line)| {
        let entry = KnownHosts::new(text).next()?;
        let mut fields = text.split_whitespace().peekable();
        let marker = fields.next_if(|field| field.starts_with('@')).map(|marker| marker.parse().unwrap_or(Marker::Revoked));
        let hosts = fields.next().and_then(|stated| stated.parse::<HostPatterns>().ok().filter(|hosts| hosts.to_string() == stated));
        let key = entry.and_then(|entry| hosts.is_some().then(|| PublicKey::from(entry)).ok_or(ssh_key::Error::FormatEncoding));
        let key = key.inspect_err(|error| tracing::warn!(path = %path.display(), line, %error, "could not read a line of known hosts"));
        Some((marker, hosts, key.map_err(|source| SshError::KnownHostsLine { path: path.to_owned(), line, source: Box::new(source) })))
    });
    Ok(lines.collect())
}

fn matches_host_patterns(patterns: &HostPatterns, name: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => Hmac::<Sha1>::new_from_slice(salt).is_ok_and(|keyed| keyed.chain_update(name.to_ascii_lowercase()).verify_slice(hash).is_ok()),
        HostPatterns::Patterns(patterns) => {
            let is_met = |pattern: &str| matches_host_pattern(pattern.as_bytes(), name.as_bytes());
            patterns.iter().any(|pattern| is_met(pattern)) && !patterns.iter().filter_map(|pattern| pattern.strip_prefix('!')).any(is_met)
        }
    }
}

fn matches_host_pattern(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', rest @ ..], _) => matches_host_pattern(rest, name) || name.split_first().is_some_and(|(_, left)| matches_host_pattern(pattern, left)),
        ([wanted, rest @ ..], [found, left @ ..]) => (*wanted == b'?' || wanted.eq_ignore_ascii_case(found)) && matches_host_pattern(rest, left),
        _ => false,
    }
}
