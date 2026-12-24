use core::fmt;
use core::str::FromStr;
use std::io::{Read, Write};

use age::{DecryptError, Decryptor, Encryptor, Identity, IdentityFile, Recipient, pq};
use bytes::Bytes;
use chacha20poly1305::aead::{Aead, Generate, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::{DeserializeFromStr, SerializeDisplay, serde_as};

use crate::errors::StateFailure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct StateKey {
    #[debug(skip)]
    identities: Vec<Box<dyn Identity + Send + Sync>>,
    readers: Readers,
}

impl StateKey {
    #[must_use]
    pub fn generate() -> SecretString { pq::Identity::generate().to_string() }

    #[must_use]
    pub const fn readers(&self) -> &Readers { &self.readers }

    pub fn open(&self, sealed: &[u8]) -> Result<SecretSlice<u8>, StateFailure> {
        let refused = |source| match source {
            DecryptError::NoMatchingKeys => StateFailure::key("is not among the readers. One of them can add its public key"),
            source => StateFailure::key(source),
        };
        let mut bytes = Vec::new();
        let mut contents = Decryptor::new_buffered(sealed).and_then(|sealed| sealed.decrypt(self.identities.iter().map(|identity| identity.as_ref() as &dyn Identity))).map_err(refused)?;
        contents.read_to_end(&mut bytes).map_err(StateFailure::key)?;
        Ok(bytes.into())
    }
}

impl FromStr for StateKey {
    type Err = StateFailure;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let trimmed = text.lines().map(str::trim).collect::<Vec<_>>().join("\n");
        let file = IdentityFile::from_buffer(trimmed.as_bytes()).map_err(StateFailure::key)?;
        let mut recipients = Vec::new();
        file.write_recipients_file(&mut recipients).map_err(StateFailure::key)?;
        let readers = str::from_utf8(&recipients).map_err(StateFailure::key)?.parse()?;
        Ok(Self { identities: file.into_identities().map_err(StateFailure::key)?, readers })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeDisplay, DeserializeFromStr)]
pub struct Readers(Vec<String>);

impl fmt::Display for Readers {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|reader| writeln!(out, "{reader}")) }
}

impl FromStr for Readers {
    type Err = StateFailure;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let named = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).map(str::to_owned);
        let mut readers = Self(named.collect());
        readers.0.sort_unstable();
        readers.0.dedup();
        readers.encryptor().map(|_| readers)
    }
}

impl Readers {
    pub fn seal(&self, contents: &[u8]) -> Result<Vec<u8>, StateFailure> {
        let written = self.encryptor()?.wrap_output(Vec::new()).and_then(|mut output| {
            output.write_all(contents)?;
            output.finish()
        });
        written.map_err(StateFailure::key)
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> { self.0.iter().map(String::as_str) }

    pub(crate) fn shares(&self, key: &StateKey) -> bool { key.readers.0.iter().any(|reader| self.0.contains(reader)) }

    fn encryptor(&self) -> Result<Encryptor, StateFailure> {
        let parse = |(line, reader): (usize, &String)| reader.parse::<pq::Recipient>().map_err(|_| StateFailure::key(format_args!("names no post-quantum age recipient on line {line}")));
        let readers = (1..).zip(&self.0).map(parse).collect::<Result<Vec<_>, _>>()?;
        Encryptor::with_recipients(readers.iter().map(|reader| -> &dyn Recipient { reader })).map_err(StateFailure::key)
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Vault {
    pub(crate) readers: Readers,
    #[serde_as(as = "Base64")]
    key: Vec<u8>,
}

#[derive(derive_more::Debug)]
#[debug("Seal")]
pub(crate) struct Seal(Option<XChaCha20Poly1305>);

impl Vault {
    pub(crate) fn create(readers: Option<Readers>) -> Result<(Option<Self>, Seal), StateFailure> {
        let Some(readers) = readers else { return Ok((None, Seal(None))) };
        let key = Key::generate();
        let sealed = readers.seal(&key)?;
        Ok((Some(Self { readers, key: sealed }), Seal(Some(XChaCha20Poly1305::new(&key)))))
    }
}

impl Seal {
    pub(crate) fn of(vault: Option<&Vault>, key: Option<&StateKey>) -> Result<Self, StateFailure> {
        let open = |sealed: &Vault| {
            let held = key.ok_or_else(|| StateFailure::key("is required to read this environment"))?.open(&sealed.key)?;
            XChaCha20Poly1305::new_from_slice(held.expose_secret()).map_err(StateFailure::key)
        };
        vault.map(open).transpose().map(Self)
    }

    pub(crate) fn seal(&self, key: &Path, contents: Vec<u8>) -> Result<Bytes, StateFailure> {
        match &self.0 {
            None => Ok(contents.into()),
            Some(cipher) => {
                let nonce = XNonce::generate();
                let sealed = cipher.encrypt(&nonce, Payload { msg: &contents, aad: key.as_ref().as_bytes() }).map_err(StateFailure::key)?;
                Ok([nonce.as_slice(), &sealed].concat().into())
            }
        }
    }

    pub(crate) fn open(&self, key: &Path, sealed: &[u8]) -> Result<Vec<u8>, StateFailure> {
        match (&self.0, sealed.split_first_chunk::<24>()) {
            (None, _) => Ok(sealed.to_vec()),
            (Some(cipher), Some((nonce, sealed))) => cipher.decrypt(nonce.into(), Payload { msg: sealed, aad: key.as_ref().as_bytes() }).map_err(StateFailure::key),
            (Some(_), None) => Err(StateFailure::key("cannot open a truncated record")),
        }
    }
}
