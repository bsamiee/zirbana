use core::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};
use core::num::NonZero;
use core::{fmt, iter};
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
use serde::de::{DeserializeSeed, Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use zirbana_types::{Generated, MIGRATOR, Name};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    Login,
    Migrated,
    Key,
}

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub instances: BTreeMap<Name, Instance>,
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    pub secrets: BTreeMap<Generated, SecretString>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    #[serde_as(as = "Spelled")]
    pub shares: BTreeMap<String, Share>,
}

#[derive(Debug, Clone)]
pub enum Share {
    Login { password: SecretString },
    Migrated { password: SecretString, migrator: SecretString },
    Key { id: SecretString, secret: SecretString },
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
    pub port: NonZero<u16>,
    pub was: NonZero<u16>,
}

// --- [CODECS] --------------------------------------------------------------------------

struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S>(source: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_str(source.expose_secret())
    }
}

#[serde_as]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    #[serde_as(serialize_as = "MapPreventDuplicates<_, Exposed>", deserialize_as = "MapPreventDuplicates<_, _>")]
    secrets: BTreeMap<String, SecretString>,
}

struct Spelled;

impl SerializeAs<BTreeMap<String, Share>> for Spelled {
    fn serialize_as<S>(source: &BTreeMap<String, Share>, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        let written = |spelling: &String, share: &Share| {
            let named = match share {
                Share::Login { password } => vec![(spelling.clone(), password)],
                Share::Migrated { password, migrator: owner } => vec![(spelling.clone(), password), (migrator(spelling), owner)],
                Share::Key { id, secret } => vec![(Generated::AccessKeyId.to_string(), id), (Generated::SecretAccessKey.to_string(), secret)],
            };
            Written { secrets: named.into_iter().map(|(name, text)| (name, text.clone())).collect() }
        };
        serializer.collect_map(source.iter().map(|(spelling, share)| (spelling, written(spelling, share))))
    }
}

impl<'de> DeserializeAs<'de, BTreeMap<String, Share>> for Spelled {
    fn deserialize_as<D>(deserializer: D) -> Result<BTreeMap<String, Share>, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_map(Self)
    }
}

impl<'de> Visitor<'de> for Spelled {
    type Value = BTreeMap<String, Share>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("a map of each share's spelling to its secrets") }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where A: MapAccess<'de> {
        let mut shares = BTreeMap::new();
        while let Some(spelling) = map.next_key::<String>()? {
            let decoded = map.next_value_seed(Spelling(&spelling))?;
            if shares.insert(spelling, decoded).is_some() {
                return Err(A::Error::custom("invalid entry: found duplicate key"));
            }
        }
        Ok(shares)
    }
}

struct Spelling<'spelling>(&'spelling str);

impl<'de> DeserializeSeed<'de> for Spelling<'_> {
    type Value = Share;

    fn deserialize<D>(self, deserializer: D) -> Result<Share, D::Error>
    where D: Deserializer<'de> {
        let (Self(spelling), Written { secrets: texts }) = (self, Written::deserialize(deserializer)?);
        let held = |name: &str| texts.get(name).cloned();
        let [key, hidden] = [Generated::AccessKeyId, Generated::SecretAccessKey].map(|word| held(&word.to_string()));
        match (texts.len(), held(spelling), held(&migrator(spelling)), key, hidden) {
            (1, Some(password), _, _, _) => Ok(Share::Login { password }),
            (2, Some(password), Some(owner), _, _) => Ok(Share::Migrated { password, migrator: owner }),
            (2, _, _, Some(id), Some(secret)) => Ok(Share::Key { id, secret }),
            _ => Err(D::Error::custom(format_args!(
                "share `{spelling}` holds no secrets but `{spelling}`, `{spelling}` and `{}`, or `{}` and `{}`",
                migrator(spelling),
                Generated::AccessKeyId,
                Generated::SecretAccessKey
            ))),
        }
    }
}

fn migrator(spelling: &str) -> String { format!("{spelling}{MIGRATOR}") }

// --- [OPERATIONS] ----------------------------------------------------------------------

fn draw<R>(secret: Generated, random: &mut R) -> SecretString
where R: CryptoRng {
    match secret {
        Generated::KeyEncryptionKey => hex::encode(random.random::<[u8; 32]>()).into(),
        Generated::Password | Generated::SecretAccessKey => Alphanumeric.sample_string(random, 32).into(),
        Generated::AccessKeyId => {
            let character = |drawn: u8| match drawn {
                digit @ 0..10 => char::from(b'0' + digit),
                letter => char::from(b'A' + letter - 10),
            };
            iter::repeat_with(|| character(random.random_range(0..36))).take(32).collect::<String>().into()
        }
    }
}

pub fn drawn<R>(record: &Record, wanted: &[Part<'_>], volumes: &BTreeSet<String>, mut random: R) -> Result<Record, NEVec<Lost>>
where R: CryptoRng {
    let lacks = |part: &&Part<'_>| part.secrets.iter().any(|secret| record.instances.get(&part.instance).is_none_or(|held| !held.secrets.contains_key(secret)));
    let lost = wanted.iter().filter(|part| volumes.contains(part.volume)).filter(lacks).map(|part| Lost { instance: part.instance.clone(), volume: part.volume.to_owned() });
    NEVec::try_from_vec(lost.collect()).map_or(Ok(()), Err)?;
    let instances = wanted.iter().fold(record.instances.clone(), |mut instances, part| {
        let held = &mut instances.entry(part.instance.clone()).or_default().secrets;
        for &secret in part.secrets {
            held.entry(secret).or_insert_with(|| draw(secret, &mut random));
        }
        instances
    });
    Ok(Record { instances })
}

pub fn shared<'asked, R>(record: &Record, instance: &Name, asked: impl IntoIterator<Item = (&'asked str, Holds)>, mut random: R) -> Record
where R: CryptoRng {
    let mut drawing = |secret: Generated| draw(secret, &mut random);
    let instances = asked.into_iter().fold(record.instances.clone(), |mut instances, (spelling, holds)| {
        let shares = &mut instances.entry(instance.clone()).or_default().shares;
        let next = match (shares.remove(spelling), holds) {
            (Some(Share::Login { password }), Holds::Migrated) => Share::Migrated { password, migrator: drawing(Generated::Password) },
            (Some(held @ (Share::Login { password: _ } | Share::Migrated { password: _, migrator: _ })), Holds::Login)
            | (Some(held @ Share::Migrated { password: _, migrator: _ }), Holds::Migrated)
            | (Some(held @ Share::Key { id: _, secret: _ }), Holds::Key) => held,
            (None | Some(Share::Key { id: _, secret: _ }), Holds::Login) => Share::Login { password: drawing(Generated::Password) },
            (None | Some(Share::Key { id: _, secret: _ }), Holds::Migrated) => Share::Migrated { password: drawing(Generated::Password), migrator: drawing(Generated::Password) },
            (None | Some(Share::Login { password: _ } | Share::Migrated { password: _, migrator: _ }), Holds::Key) =>
                Share::Key { id: drawing(Generated::AccessKeyId), secret: drawing(Generated::SecretAccessKey) },
        };
        shares.insert(spelling.to_owned(), next);
        instances
    });
    Record { instances }
}

pub fn ported<'wanted>(record: &Record, wanted: impl IntoIterator<Item = (&'wanted Name, NonZero<u16>)>, published: &BTreeSet<NonZero<u16>>) -> io::Result<(Record, BTreeSet<Replaced>)> {
    let kept = record.instances.values().flat_map(|instance| instance.ports.values().copied()).collect::<BTreeSet<_>>();
    let six = |port: NonZero<u16>| -> rustix::io::Result<Option<OwnedFd>> {
        let socket = match socket(AddressFamily::INET6, SocketType::STREAM, None) {
            Err(Errno::AFNOSUPPORT) => return Ok(None),
            made => made?,
        };
        fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
        sockopt::set_ipv6_v6only(&socket, true)?;
        match bind(&socket, &SocketAddrV6::new(Ipv6Addr::LOCALHOST, port.get(), 0, 0)) {
            Err(Errno::ADDRNOTAVAIL) => Ok(None),
            bound => bound.map(|()| Some(socket)),
        }
    };
    let rebind = |port: NonZero<u16>| TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())).and_then(|four| Ok((four, six(port)?)));
    let free = |listeners: &mut Vec<(TcpListener, Option<OwnedFd>)>| loop {
        let four = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let Some(port) = NonZero::new(four.local_addr()?.port()) else { continue };
        match six(port) {
            Ok(bound) if !kept.contains(&port) => {
                listeners.push((four, bound));
                break Ok::<_, io::Error>(port);
            }
            Ok(bound) => listeners.push((four, bound)),
            Err(Errno::ADDRINUSE) => listeners.push((four, None)),
            Err(failed) => return Err(failed.into()),
        }
    };
    let start = (record.clone(), BTreeSet::new(), Vec::new());
    let wanted = wanted.into_iter().collect::<BTreeSet<_>>();
    let (ported, replaced, _listeners) = wanted.into_iter().try_fold(start, |(mut ported, mut replaced, mut listeners), (instance, port)| {
        let loopback = record.instances.get(instance).and_then(|held| held.ports.get(&port)).copied();
        let rebound = loopback.filter(|kept_port| !published.contains(kept_port)).map(rebind);
        let now = match (loopback, rebound) {
            (Some(was), None) => was,
            (Some(was), Some(Ok(bound))) => {
                listeners.push(bound);
                was
            }
            (Some(was), Some(Err(taken))) if taken.kind() == io::ErrorKind::AddrInUse => {
                replaced.insert(Replaced { instance: instance.clone(), port, was });
                free(&mut listeners)?
            }
            (_, Some(Err(source))) => return Err(source),
            (None, _) => free(&mut listeners)?,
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
