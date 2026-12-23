use core::str::FromStr;
use core::{fmt, slice};
use std::io::{self, Read};
use std::sync::Arc;

use age::{DecryptError, Decryptor, pq, x25519};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretSlice, SecretString};

use crate::errors::StateFailure;

// --- [IDENTITIES] ----------------------------------------------------------------------

#[derive(Clone)]
enum Identity {
    Hybrid(Box<pq::Identity>),
    Classic(x25519::Identity),
}

#[derive(Clone)]
pub struct StateKey(NEVec<Identity>);

impl fmt::Debug for StateKey {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct(stringify!(StateKey)).finish_non_exhaustive() }
}

impl From<pq::Identity> for StateKey {
    fn from(identity: pq::Identity) -> Self { Self(NEVec::new(Identity::Hybrid(Box::new(identity)))) }
}

impl From<x25519::Identity> for StateKey {
    fn from(identity: x25519::Identity) -> Self { Self(NEVec::new(Identity::Classic(identity))) }
}

impl FromStr for StateKey {
    type Err = StateFailure;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let identities = (1..)
            .zip(text.lines().map(str::trim))
            .filter(|(_, key)| !key.is_empty() && !key.starts_with('#'))
            .map(|(line, key)| {
                key.parse()
                    .map(Box::new)
                    .map(Identity::Hybrid)
                    .or_else(|_| key.parse().map(Identity::Classic))
                    .map_err(|_| StateFailure::Key { reason: format!("contains an invalid age identity on line {line}") })
            })
            .collect::<Result<Vec<_>, _>>()?;
        NEVec::try_from_vec(identities).map(Self).ok_or_else(|| StateFailure::Key { reason: "contains no age identity".to_owned() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl StateKey {
    #[must_use]
    pub fn generate() -> Self { pq::Identity::generate().into() }

    #[must_use]
    pub fn export_primary(&self) -> SecretString {
        match self.0.first() {
            Identity::Hybrid(key) => key.to_string(),
            Identity::Classic(key) => key.to_string(),
        }
    }

    pub(super) fn seal(&self, bytes: &[u8]) -> io::Result<Arc<[u8]>> {
        match self.0.first() {
            Identity::Hybrid(key) => age::encrypt(&key.to_public(), bytes),
            Identity::Classic(key) => age::encrypt(&key.to_public(), bytes),
        }
        .map(Arc::from)
        .map_err(io::Error::other)
    }

    pub(super) fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, DecryptError> { read_all(self.0.as_ref(), sealed) }

    pub(super) fn reseal(&self, sealed: &[u8]) -> Result<Option<Arc<[u8]>>, DecryptError> {
        let (primary, fallbacks) = self.0.split_first();
        match opened(slice::from_ref(primary), sealed) {
            Ok(mut stream) => Ok(io::copy(&mut stream, &mut io::sink()).map(|_| None)?),
            Err(DecryptError::NoMatchingKeys) if !fallbacks.is_empty() => Ok(Some(self.seal(SecretSlice::from(read_all(fallbacks, sealed)?).expose_secret())?)),
            Err(source) => Err(source),
        }
    }
}

fn read_all(identities: &[Identity], sealed: &[u8]) -> Result<Vec<u8>, DecryptError> {
    let mut bytes = Vec::new();
    opened(identities, sealed)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn opened(identities: &[Identity], sealed: &[u8]) -> Result<impl Read, DecryptError> {
    let keys = identities.iter().map(|identity| -> &dyn age::Identity {
        match identity {
            Identity::Hybrid(key) => key.as_ref(),
            Identity::Classic(key) => key,
        }
    });
    Decryptor::new_buffered(sealed)?.decrypt(keys)
}
