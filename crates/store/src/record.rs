//! A backend's record as data: what it holds, its bytes, what a command draws and keeps, and the hash a database share holds.

use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::{CryptoRng, RngExt as _};
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use serde_path_to_error::{Error, Track};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use sha2::{Digest as _, Sha256};
use zirbana_types::Name;

/// What the store keeps for one backend: each instance of a part by its name (decision 455).
///
/// It holds no version, since the engine alone writes it, and a field a newer engine adds reads as that field's default from a record that
/// lacks it.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

/// What one instance keeps: each password and key by the word its member gives it, each loopback port by the container port it publishes
/// (decision 360), and each share by its spelling.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<String, String>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub ports: BTreeMap<u16, u16>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub shares: BTreeMap<String, Share>,
}

/// A share's credential by word, and the SHA-256 of `structure_hash` that a development database share took (decision 462).
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<String, String>,
    pub structure: Option<String>,
}

/// How a secret is drawn (decision 286).
#[derive(Debug, Clone, Copy)]
pub enum Secret {
    /// 32 letters and digits, which need no encoding in a URL: every password and key but one.
    Letters,
    /// 32 bytes written as 64 lowercase hex digits, the one form SeaweedFS takes its key-encryption key in.
    Bytes,
}

/// An instance a command wants, the volume its part keeps data in, and each secret its member needs, by word.
#[derive(Debug)]
pub struct Part<'part> {
    pub instance: Name,
    pub volume: &'part str,
    pub secrets: &'part [(&'part str, Secret)],
}

/// A wanted instance the record lacks while Docker holds its volume, where its part's password was written (decision 456).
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
/// Each instance the record holds is kept as it is, each it lacks takes a secret of each word its member names, drawn from `random` (decision
/// 286), and every instance no command wants is kept with its volume. A wanted instance the record lacks while Docker holds its volume is
/// refused, each such instance named with its volume, and nothing is drawn (decision 456).
pub fn drawn<R>(record: &Record, wanted: &[Part<'_>], volumes: &BTreeSet<String>, mut random: R) -> Result<Record, NEVec<Lost>>
where R: CryptoRng {
    let lacked = wanted.iter().filter(|part| !record.instances.contains_key(&part.instance));
    let lost = lacked.clone().filter(|part| volumes.contains(part.volume)).map(|part| Lost { instance: part.instance.clone(), volume: part.volume.to_owned() }).collect();
    let made = lacked.map(|part| {
        let secrets = part.secrets.iter().map(|(word, secret)| {
            let drawn = match secret {
                Secret::Letters => Alphanumeric.sample_string(&mut random, 32),
                Secret::Bytes => hex::encode(random.random::<[u8; 32]>()),
            };
            ((*word).to_owned(), drawn)
        });
        (part.instance.clone(), Instance { secrets: secrets.collect(), ..Instance::default() })
    });
    NEVec::try_from_vec(lost).map_or_else(|| Ok(Record { instances: iter::chain(record.instances.clone(), made).collect() }), Err)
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
