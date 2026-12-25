use core::num::NonZero;
use core::{iter, slice};
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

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
    pub async fn with_known_hosts(self, files: impl IntoIterator<Item = PathBuf>, host: Arc<str>, port: NonZero<u16>) -> Result<Self, SshError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let reading = spawn_blocking(move || {
            let mut lines = files.iter().map(|path| recorded(path)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Vec<_>>();
            let exact = match port.get() {
                22 => host.to_string(),
                port => format!("[{host}]:{port}"),
            };
            let mut named = |marker: Option<Marker>, name: &str| {
                let about = lines.extract_if(.., |(marked, hosts, _)| *marked == marker && hosts.as_ref().is_none_or(|hosts| is_named(hosts, name)));
                about.map(|(.., key)| key).collect::<Vec<_>>()
            };
            let revoked = [exact.as_str(), host.as_ref()].map(|name| named(Some(Marker::Revoked), name)).into_iter().flatten().collect::<Result<Vec<_>, _>>()?;
            let mut found = |marker, is_final: bool| Some(named(marker, &exact)).filter(|keys| is_final || !keys.is_empty()).unwrap_or_else(|| named(marker, &host));
            let stated = [found(None, self.accepts_new), found(Some(Marker::CertAuthority), false)];
            let is_unknown = self.keys.is_empty() && self.authorities.is_empty() && stated.iter().flatten().all(Result::is_err);
            let [keys, authorities] = stated.map(|keys| keys.into_iter().filter(|key| is_unknown || key.is_ok()).collect::<Result<Vec<_>, _>>());
            Ok(Self { keys: [self.keys, keys?].concat(), authorities: [self.authorities, authorities?].concat(), revoked: [self.revoked, revoked].concat(), ..self })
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
        let first = || seen.get_or_init(|| PublicKey::new(key.clone(), ""));
        let known = match self.keys.as_slice() {
            [] if self.accepts_any() => slice::from_ref(first()),
            keys => keys,
        };
        let certified = certificate.map(|certificate| self.certified(host, certificate));
        let is_trusted = matches!(certified, Some(Ok(()))) || among(known, key);
        is_trusted.ok_or_else(|| match known {
            [] => refused(certified.and_then(Result::err)),
            stated =>
                SshError::HostKey { host: host.to_owned(), expected: stated.iter().map(|held| held.fingerprint(HashAlg::Sha256)).collect(), presented: Box::new(key.fingerprint(HashAlg::Sha256)) },
        })?;
        first();
        Ok(())
    }

    fn certified(&self, host: &str, certificate: &Certificate) -> Result<(), ssh_key::Error> {
        certificate.validate(&self.authorities.iter().map(|authority| authority.fingerprint(HashAlg::Sha256)).collect::<Vec<_>>())?;
        let names_host = certificate.valid_principals().iter().any(|principal| is_match(principal, host));
        (names_host && certificate.critical_options().is_empty()).ok_or(ssh_key::Error::CertificateValidation)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recorded(path: &Path) -> Result<Vec<(Option<Marker>, Option<HostPatterns>, Result<PublicKey, SshError>)>, SshError> {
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
