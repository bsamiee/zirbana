use core::marker::PhantomData;
use core::ops::BitOr;
use core::{fmt, str::FromStr};
use std::collections::BTreeMap;
use std::io::{Read, Write};

use age::{DecryptError, Decryptor, Encryptor, Identity, Recipient, pq};
use chacha20poly1305::aead::{Aead, Generate, Payload};
use chacha20poly1305::{AeadInOut, Key, KeyInit, XChaCha20Poly1305, XNonce};
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay, base64::Base64, serde_as};
use sha2::{Digest, Sha256};

use crate::errors::{KeyFault, StateFailure};
use crate::records::Value;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct StateKey {
    #[debug(skip)]
    identities: Vec<pq::Identity>,
    readers: Readers,
}

impl StateKey {
    pub fn generate() -> SecretString { pq::Identity::generate().to_string() }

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

impl BitOr for &Readers {
    type Output = Readers;

    fn bitor(self, other: Self) -> Readers { Readers(self.0.iter().chain(&other.0).map(|(name, reader)| (name.clone(), reader.clone())).collect()) }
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

    pub fn is_subset(&self, other: &Self) -> bool { self.0.keys().all(|reader| other.0.contains_key(reader)) }

    fn digest(&self) -> [u8; 32] { Sha256::digest(self.to_string().as_bytes()).0 }

    pub fn shares(&self, key: &StateKey) -> bool { key.readers.iter().any(|reader| self.0.contains_key(reader)) }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Sealed<T> {
    readers: Option<Readers>,
    #[serde_as(as = "Base64")]
    contents: Vec<u8>,
    #[serde(skip)]
    value: PhantomData<fn() -> T>,
}

impl<T: Value> Sealed<T> {
    pub fn new(value: &T, readers: Option<Readers>) -> Result<Self, StateFailure> {
        let plain = serde_json::to_vec(value)?;
        let contents = match &readers {
            Some(readers) => readers.seal(&plain)?,
            None => plain,
        };
        Ok(Self { readers, contents, value: PhantomData })
    }

    pub const fn readers(&self) -> Option<&Readers> { self.readers.as_ref() }

    pub fn open(&self, key: Option<&StateKey>) -> Result<T, StateFailure> {
        let opened = self.readers.as_ref().map(|_| key.ok_or(StateFailure::Key(KeyFault::Missing))?.open(&self.contents)).transpose()?;
        let mut input = serde_json::Deserializer::from_slice(opened.as_ref().map_or(self.contents.as_slice(), |opened| opened.expose_secret()));
        serde_path_to_error::deserialize(&mut input).map_err(|source| StateFailure::Unread { at: "a value sealed to its readers".to_owned(), source: source.into() })
    }
}

#[serde_as]
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Debug)]
#[serde(transparent)]
#[debug("DataKey")]
pub(crate) struct DataKey(#[serde_as(as = "Base64")] [u8; 32]);

impl DataKey {
    pub(crate) fn generate() -> Self { Self(Key::generate().0) }

    pub(crate) fn fingerprint(&self) -> String { hex::encode(Sha256::digest(self.0)) }

    pub(crate) fn seal(&self, label: &[u8], mut contents: Vec<u8>) -> Result<Vec<u8>, StateFailure> {
        let nonce = XNonce::generate();
        self.cipher().encrypt_in_place(&nonce, label, &mut contents).map_err(|source| StateFailure::Sealing(source.into()))?;
        Ok([nonce.as_slice(), &contents].concat())
    }

    pub(crate) fn open(&self, label: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let (nonce, sealed) = sealed.split_first_chunk::<24>()?;
        self.cipher().decrypt(nonce.into(), Payload { msg: sealed, aad: label }).ok()
    }

    fn cipher(&self) -> XChaCha20Poly1305 { XChaCha20Poly1305::new((&self.0).into()) }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Vault {
    pub(crate) readers: Readers,
    #[serde_as(as = "Base64")]
    sealed: Vec<u8>,
}

impl Vault {
    pub(crate) fn verify_reader(self, key: Option<&StateKey>) -> Result<Readers, StateFailure> {
        key.filter(|key| self.readers.shares(key)).map(|key| self.open(Some(key))).transpose()?;
        Ok(self.readers)
    }

    fn open(&self, key: Option<&StateKey>) -> Result<DataKey, StateFailure> {
        let contents = key.ok_or(StateFailure::Key(KeyFault::Missing))?.open(&self.sealed)?;
        let opened = contents.expose_secret().split_first_chunk::<32>().filter(|(_, digest)| **digest == self.readers.digest());
        opened.map(|(data, _)| DataKey(*data)).ok_or_else(|| StateFailure::altered("the list of readers"))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Seal(Option<(Vault, DataKey)>);

impl Seal {
    pub(crate) fn create(readers: Option<Readers>) -> Result<Self, StateFailure> {
        let created = readers.map(|readers| {
            let key = DataKey::generate();
            let sealed = readers.seal(&[key.0, readers.digest()].concat())?;
            Ok::<_, StateFailure>((Vault { readers, sealed }, key))
        });
        created.transpose().map(Self)
    }

    pub(crate) fn of(vault: Option<&Vault>, key: Option<&StateKey>) -> Result<Self, StateFailure> { vault.map(|vault| vault.open(key).map(|key| (vault.clone(), key))).transpose().map(Self) }

    pub(crate) fn vault(&self) -> Option<&Vault> { self.0.as_ref().map(|(vault, _)| vault) }

    pub(crate) fn derive(&self, contents: &[u8]) -> DataKey {
        let secret = self.0.as_ref().map_or_default(|(_, key)| key.0.as_slice());
        DataKey(Sha256::new_with_prefix(secret).chain_update(Sha256::digest(contents)).finalize().0)
    }

    pub(crate) fn seal(&self, place: &Path, contents: Vec<u8>) -> Result<Vec<u8>, StateFailure> {
        match &self.0 {
            Some((_, key)) => key.seal(place.as_ref().as_bytes(), contents),
            None => Ok(contents),
        }
    }

    pub(crate) fn open(&self, place: &Path, sealed: &[u8]) -> Result<Vec<u8>, StateFailure> {
        match &self.0 {
            Some((_, key)) => key.open(place.as_ref().as_bytes(), sealed).ok_or_else(|| StateFailure::altered(format_args!("`{place}`"))),
            None => Ok(sealed.to_vec()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn key_lines(text: &str) -> impl Iterator<Item = (usize, &str)> { (1..).zip(text.lines().map(str::trim)).filter(|(_, line)| !line.is_empty() && !line.starts_with('#')) }
