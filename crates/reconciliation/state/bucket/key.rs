use core::fmt;
use core::str::FromStr;
use std::io::Read;

use age::{Decryptor, pq, x25519};
use nonempty_collections::NEVec;
use secrecy::SecretString;

use crate::error::StateFailure;

// --- [IDENTITIES] ----------------------------------------------------------------------

#[derive(Clone)]
enum Identity {
    Hybrid(Box<pq::Identity>),
    Classic(x25519::Identity),
}

#[derive(Clone)]
pub struct StateKey(NEVec<Identity>);

impl fmt::Debug for StateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct(stringify!(StateKey)).finish_non_exhaustive() }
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
        let identities = text
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                let key = line.trim();
                (!key.is_empty() && !key.starts_with('#')).then_some((index + 1, key))
            })
            .map(|(line, key)| key.parse().map(Box::new).map(Identity::Hybrid).or_else(|_| key.parse().map(Identity::Classic)).map_err(|_| StateFailure::InvalidKey { line }))
            .collect::<Result<Vec<_>, _>>()?;
        NEVec::try_from_vec(identities).map(Self).ok_or(StateFailure::EmptyKey)
    }
}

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

    pub(super) fn seal(&self, bytes: &[u8]) -> Result<Vec<u8>, age::EncryptError> {
        match self.0.first() {
            Identity::Hybrid(key) => age::encrypt(&key.to_public(), bytes),
            Identity::Classic(key) => age::encrypt(&key.to_public(), bytes),
        }
    }

    pub(super) fn open(&self, bytes: &[u8]) -> Result<Vec<u8>, age::DecryptError> {
        let keys = self.0.iter().map(|key| -> &dyn age::Identity {
            match key {
                Identity::Hybrid(key) => key.as_ref(),
                Identity::Classic(key) => key,
            }
        });
        let mut plaintext = Vec::new();
        Decryptor::new_buffered(bytes)?.decrypt(keys)?.read_to_end(&mut plaintext)?;
        Ok(plaintext)
    }
}
