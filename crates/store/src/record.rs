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

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(serialize_as = "MapPreventDuplicates<DisplayFromStr, _>", deserialize_as = "MapPreventDuplicates<DisplayFromStr, Object<Instance>>")]
    pub instances: BTreeMap<Name, Instance>,
}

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

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<String, SecretString>,
}

struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S>(source: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_str(source.expose_secret())
    }
}

#[derive(Debug)]
pub struct Part<'part> {
    pub instance: Name,
    pub volume: &'part str,
    pub secrets: &'part [Generated],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Lost {
    pub instance: Name,
    pub volume: String,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Replaced {
    pub instance: Name,
    pub port: u16,
    pub was: u16,
}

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

#[derive(Debug, Clone, Copy)]
pub struct Asked<'asked> {
    pub spelling: &'asked str,
    pub holds: Holds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    Login,
    Migrated,
    Key,
}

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

pub fn ported<'wanted>(record: &Record, wanted: impl IntoIterator<Item = (&'wanted Name, u16)>, published: &BTreeSet<u16>) -> io::Result<(Record, BTreeSet<Replaced>)> {
    let kept = record.instances.values().flat_map(|instance| instance.ports.values().copied()).collect::<BTreeSet<_>>();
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
