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
            .map(|(line, key)| key.parse().map(Box::new).map(Identity::Hybrid).or_else(|_| key.parse().map(Identity::Classic)).map_err(|_| StateFailure::InvalidKey { line }))
            .collect::<Result<Vec<_>, _>>()?;
        NEVec::try_from_vec(identities).map(Self).ok_or(StateFailure::EmptyKey)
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

    pub(super) fn seal(&self, bytes: &[u8]) -> Result<Arc<[u8]>, StateFailure> {
        let sealed = match self.0.first() {
            Identity::Hybrid(key) => age::encrypt(&key.to_public(), bytes),
            Identity::Classic(key) => age::encrypt(&key.to_public(), bytes),
        };
        Ok(sealed?.into())
    }

    pub(super) fn open(&self, object: &str, sealed: &[u8]) -> Result<Vec<u8>, StateFailure> { read_all(self.0.as_ref(), object, sealed) }

    pub(super) fn reseal(&self, object: &str, sealed: &[u8]) -> Result<Option<Arc<[u8]>>, StateFailure> {
        let (primary, fallbacks) = self.0.split_first();
        match opened(slice::from_ref(primary), sealed) {
            Ok(mut stream) => io::copy(&mut stream, &mut io::sink())
                .map(|_| None)
                .map_err(|source| StateFailure::Sealed { object: object.to_owned(), source: DecryptError::from(source) }),
            Err(DecryptError::NoMatchingKeys) if !fallbacks.is_empty() => self.seal(SecretSlice::from(read_all(fallbacks, object, sealed)?).expose_secret()).map(Some),
            Err(source) => Err(StateFailure::Sealed { object: object.to_owned(), source }),
        }
    }
}

fn read_all(identities: &[Identity], object: &str, sealed: &[u8]) -> Result<Vec<u8>, StateFailure> {
    let mut bytes = Vec::new();
    opened(identities, sealed)
        .and_then(|mut stream| stream.read_to_end(&mut bytes).map_err(DecryptError::from))
        .map(|_| bytes)
        .map_err(|source| StateFailure::Sealed { object: object.to_owned(), source })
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
