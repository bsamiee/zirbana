//! A backend's record as data: what it holds, its bytes, what a command draws and keeps, and the hash of a fixture template's name.

use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;
use std::os::fd::OwnedFd;

use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::{CryptoRng, RngExt as _};
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketType, bind, socket, sockopt};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use zirbana_types::{Generated, Name, Object};

/// What the store keeps for one backend: each instance of a part by its name (decision 455).
///
/// It holds no version, since the engine alone writes it: a field a later engine adds reads as its default from a record that lacks it, and
/// every secret shows in no `Debug`, its text written to the record alone.
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(serialize_as = "MapPreventDuplicates<DisplayFromStr, _>", deserialize_as = "MapPreventDuplicates<DisplayFromStr, Object<Instance>>")]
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
    #[serde_as(serialize_as = "MapPreventDuplicates<_, _>", deserialize_as = "MapPreventDuplicates<_, Object<Share>>")]
    pub shares: BTreeMap<String, Share>,
}

/// A share's secrets by name: a password by the login it opens, or a bucket's key by the words of its two halves, a database's comment holding the
/// hash of its folder (decision 462).
#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<String, SecretString>,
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

/// A share a request asks of an instance, by its spelling, and what its record holds for it.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'asked> {
    pub spelling: &'asked str,
    pub holds: Holds,
}

/// What a share's record holds by its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// A password for its login of its spelling's name: a database share's runtime role, or a cache's or kept data's user (decisions 279 and
    /// 328).
    Login,
    /// Its login's password, and its migrator's `<spelling>_owner`, where its database request states `structure` (decision 329).
    Migrated,
    /// Its bucket's key, an access key id and a secret access key under their words of `Generated` (decisions 281 and 537).
    Key,
}

/// The record with each secret of each share `asked` of `instance`.
///
/// Each secret the record holds is kept and each it lacks is drawn from `random` as 32 letters and digits (decision 286), and every share and
/// secret it held stays, asked or not, so a share asked again presents its held secret (decision 463).
pub fn shared<R>(record: &Record, instance: &Name, asked: &[Asked<'_>], mut random: R) -> Record
where R: CryptoRng {
    let instances = asked.iter().fold(record.instances.clone(), |mut instances, share| {
        let names = match share.holds {
            Holds::Login => vec![share.spelling.to_owned()],
            Holds::Migrated => vec![share.spelling.to_owned(), format!("{}_owner", share.spelling)],
            Holds::Key => [Generated::AccessKeyId, Generated::SecretAccessKey].map(|word| word.to_string()).into(),
        };
        let held = instances.entry(instance.clone()).or_default().shares.entry(share.spelling.to_owned()).or_default();
        for name in names {
            held.secrets.entry(name).or_insert_with(|| Alphanumeric.sample_string(&mut random, 32).into());
        }
        instances
    });
    Record { instances }
}

/// The record with a loopback port for each wanted container port of each instance, drawn before its first create, and each kept port it
/// replaced (decisions 332, 360, and 459).
///
/// A kept port stays where a container of the project publishes it, `published`, or where it is free on both addresses `localhost` reaches, and
/// every other is drawn by a bind of `127.0.0.1:0`, which the system answers with a free port, drawn again where the record keeps it or `[::1]`
/// holds it. Each listener holds its port until every port is drawn, so no two draws meet and a container port asked twice takes one, and
/// closes before any create, so Docker binds the port next.
pub fn ported<'wanted>(record: &Record, wanted: impl IntoIterator<Item = (&'wanted Name, u16)>, published: &BTreeSet<u16>) -> io::Result<(Record, BTreeSet<Replaced>)> {
    let kept = record.instances.values().flat_map(|instance| instance.ports.values().copied()).collect::<BTreeSet<_>>();
    // A bind of `[::1]:<port>` with `IPV6_V6ONLY` and no `SO_REUSEADDR`, which a `[::1]` or dual-stack holder refuses, where `std`'s bind of
    // `127.0.0.1`, whose `SO_REUSEADDR` takes a removed part's port while its clients' connections close, sees neither (section 05.3 of
    // `research/phase-06-plan.md`), or none on a computer with no IPv6 loopback, where nothing holds one. Apple's systems take no
    // `SOCK_CLOEXEC`, so the flag `std` sets on its own sockets is set after.
    let six = |port: u16| -> rustix::io::Result<Option<OwnedFd>> {
        let socket = match socket(AddressFamily::INET6, SocketType::STREAM, None) {
            Err(Errno::AFNOSUPPORT) => return Ok(None),
            made => made?,
        };
        fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
        sockopt::set_ipv6_v6only(&socket, true)?;
        match bind(&socket, &SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0)) {
            Err(Errno::ADDRNOTAVAIL) => Ok(None),
            bound => bound.map(|()| Some(socket)),
        }
    };
    // A drawn port the record keeps or `[::1]` holds stays bound until the draws end, so the next bind draws another.
    let drawn = |listeners: &mut Vec<(TcpListener, Option<OwnedFd>)>| loop {
        let four = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = four.local_addr()?.port();
        match six(port) {
            Ok(six) if !kept.contains(&port) => {
                listeners.push((four, six));
                break Ok::<_, io::Error>(port);
            }
            Ok(six) => listeners.push((four, six)),
            Err(Errno::ADDRINUSE) => listeners.push((four, None)),
            Err(failed) => return Err(failed.into()),
        }
    };
    let start = (record.clone(), BTreeSet::new(), Vec::new());
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let (ported, replaced, _listeners) = wanted.into_iter().try_fold(start, |(mut ported, mut replaced, mut listeners), (instance, port)| {
        let now = match record.instances.get(instance).and_then(|held| held.ports.get(&port)).copied() {
            Some(was) if published.contains(&was) => was,
            Some(was) => match TcpListener::bind((Ipv4Addr::LOCALHOST, was)).and_then(|four| Ok((four, six(was)?))) {
                Ok(held) => {
                    listeners.push(held);
                    was
                }
                Err(taken) if taken.kind() == io::ErrorKind::AddrInUse => {
                    replaced.insert(Replaced { instance: instance.clone(), port, was });
                    drawn(&mut listeners)?
                }
                Err(source) => return Err(source),
            },
            None => drawn(&mut listeners)?,
        };
        ported.instances.entry(instance.clone()).or_default().ports.insert(port, now);
        Ok((ported, replaced, listeners))
    })?;
    Ok((ported, replaced))
}

/// The lowercase hex SHA-256 of a database request's document form and each file of its structure folder (decision 363).
///
/// The files are taken by name and bytes in name order, each piece behind its length as eight big-endian bytes, so two folders that differ by
/// where a byte sits never hash alike.
#[must_use]
pub fn structure_hash<'folder>(form: &[u8], files: impl IntoIterator<Item = (&'folder str, &'folder [u8])>) -> String {
    let pieces = iter::once(form).chain(files.into_iter().collect::<BTreeMap<_, _>>().into_iter().flat_map(|(name, bytes)| [name.as_bytes(), bytes]));
    let digest = pieces.fold(Hash::new(), |mut digest, piece| {
        digest.update((piece.len() as u64).to_be_bytes());
        digest.update(piece);
        digest
    });
    hex::encode(digest.finalize())
}
