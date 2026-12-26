use core::{fmt, str::FromStr};
use std::collections::BTreeMap;
use std::io::{Read, Write};

use age::{DecryptError, Decryptor, Encryptor, Identity, Recipient, pq};
use bytes::Bytes;
use chacha20poly1305::aead::{Aead, Generate, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay, base64::Base64, serde_as};
use sha2::{Digest, Sha256};

use crate::errors::{KeyFault, StateFailure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct StateKey {
    #[debug(skip)]
    identities: Vec<pq::Identity>,
    readers: Readers,
}

impl StateKey {
    #[must_use]
    pub fn generate() -> SecretString { pq::Identity::generate().to_string() }

    #[must_use]
    pub const fn readers(&self) -> &Readers { &self.readers }

    pub fn open(&self, sealed: &[u8]) -> Result<SecretSlice<u8>, StateFailure> {
        let identities = self.identities.iter().map(|identity| -> &dyn Identity { identity });
        let opened = Decryptor::new_buffered(sealed).and_then(|sealed| sealed.decrypt(identities)).and_then(|mut contents| {
            let mut bytes = Vec::new();
            contents.read_to_end(&mut bytes)?;
            Ok(bytes)
        });
        opened.map(SecretSlice::from).map_err(|source| match source {
            DecryptError::NoMatchingKeys => StateFailure::Key(KeyFault::Excluded),
            source => StateFailure::Altered { at: "a value sealed to the readers".to_owned(), source: Some(source.into()) },
        })
    }
}

impl FromStr for StateKey {
    type Err = StateFailure;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parse = |(line, identity): (usize, &str)| identity.parse::<pq::Identity>().map_err(|_| StateFailure::Key(KeyFault::Unusable { line }));
        let identities = key_lines(text).map(parse).collect::<Result<Vec<_>, _>>()?;
        (!identities.is_empty()).ok_or(StateFailure::Key(KeyFault::Unusable { line: 1 }))?;
        let readers = Readers(identities.iter().map(pq::Identity::to_public).map(|reader| (reader.to_string(), reader)).collect());
        Ok(Self { identities, readers })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeDisplay, DeserializeFromStr)]
pub struct Readers(BTreeMap<String, pq::Recipient>);

impl fmt::Display for Readers {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.iter().try_for_each(|reader| writeln!(out, "{reader}")) }
}

impl FromStr for Readers {
    type Err = StateFailure;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parse = |(line, reader): (usize, &str)| reader.parse::<pq::Recipient>().map(|reader| (reader.to_string(), reader)).map_err(|_| StateFailure::Reader { line });
        let readers = key_lines(text).map(parse).collect::<Result<BTreeMap<_, _>, _>>()?;
        (!readers.is_empty()).ok_or(StateFailure::Reader { line: 1 })?;
        Ok(Self(readers))
    }
}

impl Readers {
    pub fn seal(&self, contents: &[u8]) -> Result<Vec<u8>, StateFailure> {
        let sealed = Encryptor::with_recipients(self.0.values().map(|reader| -> &dyn Recipient { reader })).and_then(|encryptor| {
            let mut output = encryptor.wrap_output(Vec::new())?;
            output.write_all(contents)?;
            Ok(output.finish()?)
        });
        sealed.map_err(|source| StateFailure::Sealing(source.into()))
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> { self.0.keys().map(String::as_str) }

    fn digest(&self) -> [u8; 32] { Sha256::digest(self.to_string().as_bytes()).0 }

    #[must_use]
    pub fn shares(&self, key: &StateKey) -> bool { key.readers.iter().any(|reader| self.0.contains_key(reader)) }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Vault {
    pub(crate) readers: Readers,
    #[serde_as(as = "Base64")]
    sealed: Vec<u8>,
}

#[derive(derive_more::Debug)]
#[debug("Seal")]
pub(crate) struct Seal(Option<XChaCha20Poly1305>);

impl Vault {
    pub(crate) fn create(readers: Option<Readers>) -> Result<(Option<Self>, Seal), StateFailure> {
        let Some(readers) = readers else { return Ok((None, Seal(None))) };
        let key = Key::generate();
        let sealed = readers.seal(&[key.as_slice(), &readers.digest()].concat())?;
        Ok((Some(Self { readers, sealed }), Seal(Some(XChaCha20Poly1305::new(&key)))))
    }

    pub(crate) fn verify_reader(self, key: Option<&StateKey>) -> Result<Readers, StateFailure> {
        key.filter(|key| self.readers.shares(key)).map(|key| self.open(Some(key))).transpose()?;
        Ok(self.readers)
    }

    fn open(&self, key: Option<&StateKey>) -> Result<XChaCha20Poly1305, StateFailure> {
        let held = key.ok_or(StateFailure::Key(KeyFault::Missing))?.open(&self.sealed)?;
        let opened = held.expose_secret().split_first_chunk::<32>().filter(|(_, digest)| **digest == self.readers.digest());
        opened.map(|(contents, _)| XChaCha20Poly1305::new(contents.into())).ok_or_else(|| StateFailure::altered("the list of readers"))
    }
}

impl Seal {
    pub(crate) fn of(vault: Option<&Vault>, key: Option<&StateKey>) -> Result<Self, StateFailure> { vault.map(|vault| vault.open(key)).transpose().map(Self) }

    pub(crate) fn seal(&self, key: &Path, contents: Vec<u8>) -> Result<Bytes, StateFailure> {
        let Some(cipher) = &self.0 else { return Ok(contents.into()) };
        let nonce = XNonce::generate();
        let sealed = cipher.encrypt(&nonce, Payload { msg: &contents, aad: key.as_ref().as_bytes() }).map_err(|source| StateFailure::Sealing(source.into()))?;
        Ok([nonce.as_slice(), &sealed].concat().into())
    }

    pub(crate) fn open(&self, key: &Path, sealed: &[u8]) -> Result<Vec<u8>, StateFailure> {
        let Some(cipher) = &self.0 else { return Ok(sealed.to_vec()) };
        let opened = sealed.split_first_chunk::<24>().and_then(|(nonce, sealed)| cipher.decrypt(nonce.into(), Payload { msg: sealed, aad: key.as_ref().as_bytes() }).ok());
        opened.ok_or_else(|| StateFailure::altered(format_args!("`{key}`")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn key_lines(text: &str) -> impl Iterator<Item = (usize, &str)> { (1..).zip(text.lines().map(str::trim)).filter(|(_, line)| !line.is_empty() && !line.starts_with('#')) }
