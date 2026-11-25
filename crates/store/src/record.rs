//! A backend's record as data: what it holds, its bytes, what a command draws and keeps, and the hash a database share holds.

use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::{CryptoRng, RngExt as _};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Deserializer;
use serde_path_to_error::{Error, Track};
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use sha2::{Digest as _, Sha256};
use zirbana_types::{Generated, Name};

/// What the store keeps for one backend: each instance of a part by its name (decision 455).
///
/// It holds no version, since the engine alone writes it: a field a later engine adds reads as its default from a record that lacks it, and
/// every secret shows in no `Debug`, its text written to the record alone.
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

/// What one instance keeps: each secret its containers read by its word (decision 286), each loopback port by the container port it publishes
/// (decision 360), and each share by its spelling.
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<Generated, SecretString>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub ports: BTreeMap<u16, u16>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub shares: BTreeMap<String, Share>,
}

/// A share's credential by word, and the SHA-256 of `structure_hash` that a development database share took (decision 462).
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<String, SecretString>,
    pub structure: Option<String>,
}

/// Writes a kept secret as its text, which `secrecy` refuses to serialize on its own.
struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S>(source: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_str(source.expose_secret())
    }
}

/// An instance a command wants, the volume its part keeps data in, and each secret its containers read, as the catalog's `secrets` names them.
#[derive(Debug)]
pub struct Part<'part> {
    pub instance: Name,
    pub volume: &'part str,
    pub secrets: &'part [Generated],
}

/// A wanted instance whose record lacks a secret it reads while Docker holds its volume, where its part's secrets were written (decision 456).
#[derive(Debug, PartialEq, Eq)]
pub struct Lost {
    pub instance: Name,
    pub volume: String,
}

/// A kept loopback port another process holds, by the container port `port` that published it and the loopback port it `was` (decision 332).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Replaced {
    pub instance: Name,
    pub port: u16,
    pub was: u16,
}

/// Reads a record from its bytes, or names the field that refused: an unknown field, a repeated key, or text after the record.
pub fn decoded(bytes: &[u8]) -> Result<Record, Error<serde_json::Error>> {
    let (mut json, mut track) = (Deserializer::from_slice(bytes), Track::new());
    let read = try {
        let record = Record::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track))?;
        json.end()?;
        record
    };
    read.map_err(|source| Error::new(track.path(), source))
}

/// The record a command writes, from its wanted parts and the names of the volumes Docker holds.
///
/// Each wanted instance keeps every secret the record holds for it and takes each it lacks, drawn from `random` as decision 286 states: 32
/// bytes as 64 lowercase hex digits for SeaweedFS's key-encryption key, and 32 letters and digits for every other, which need no encoding in a
/// URL or in `PgBouncer`'s auth file. Every instance no command wants is kept with its volume. A wanted instance that lacks a secret while Docker
/// holds its volume is refused, each such instance named with its volume, and nothing is drawn (decision 456).
pub fn drawn<R>(record: &Record, wanted: &[Part<'_>], volumes: &BTreeSet<String>, mut random: R) -> Result<Record, NEVec<Lost>>
where R: CryptoRng {
    let lacks = |part: &&Part<'_>| part.secrets.iter().any(|secret| record.instances.get(&part.instance).is_none_or(|held| !held.secrets.contains_key(secret)));
    let lost = wanted.iter().filter(lacks).filter(|part| volumes.contains(part.volume)).map(|part| Lost { instance: part.instance.clone(), volume: part.volume.to_owned() });
    NEVec::try_from_vec(lost.collect()).map_or_else(
        || {
            let instances = wanted.iter().fold(record.instances.clone(), |mut instances, part| {
                let held = instances.entry(part.instance.clone()).or_default();
                part.secrets.iter().for_each(|&secret| {
                    held.secrets.entry(secret).or_insert_with(|| match secret {
                        Generated::KeyEncryptionKey => hex::encode(random.random::<[u8; 32]>()).into(),
                        Generated::Password | Generated::AccessKeyId | Generated::SecretAccessKey => Alphanumeric.sample_string(&mut random, 32).into(),
                    });
                });
                instances
            });
            Ok(Record { instances })
        },
        Err,
    )
}

/// The record without each kept loopback port that a bind of `127.0.0.1:<port>` found `taken`, so Docker draws a new one, and each port so
/// replaced (decisions 332 and 459).
#[must_use]
pub fn replaced(record: &Record, taken: &BTreeSet<u16>) -> (Record, BTreeSet<Replaced>) {
    let mut kept = record.clone();
    let named =
        kept.instances.iter_mut().flat_map(|(instance, held)| held.ports.extract_if(.., |_, was| taken.contains(was)).map(|(port, was)| Replaced { instance: instance.clone(), port, was })).collect();
    (kept, named)
}

/// The lowercase hex SHA-256 of a database request's document form and each file of its structure folder (decision 363).
///
/// The files are taken by name and bytes in name order, each piece behind its length as eight big-endian bytes, so two folders that differ by
/// where a byte sits never hash alike.
#[must_use]
pub fn structure_hash<'folder>(form: &[u8], files: impl IntoIterator<Item = (&'folder str, &'folder [u8])>) -> String {
    let pieces = iter::once(form).chain(files.into_iter().collect::<BTreeMap<_, _>>().into_iter().flat_map(|(name, bytes)| [name.as_bytes(), bytes]));
    hex::encode(pieces.fold(Sha256::new(), |digest, piece| digest.chain_update((piece.len() as u64).to_be_bytes()).chain_update(piece)).finalize())
}
