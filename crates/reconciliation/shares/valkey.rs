use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::{StreamExt as _, stream};
use hmac_sha256::Hash;
use itertools::{EitherOrBoth, Itertools as _};
use nonempty_collections::NEVec;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, AsyncTypedCommands as _, Client, Cmd, ConnectionAddr, ErrorKind, IntoConnectionInfo as _, RedisConnectionInfo, RedisError, ToRedisArgs as _};
use secrecy::{ExposeSecret as _, SecretString};
use validated::Validated;
use zirbana_document::{Generated, Member, ports};

use crate::{Call, Instance, SharesError, TIMEOUT, Wanted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Set,
    Off,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const ADMIN: &str = "default";
const PORT: NonZero<u16> = {
    let [port] = *ports(Member::Valkey).as_array().unwrap();
    port
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    On,
    Off,
    AllKeys,
    AllCommands,
    NoPass,
    Hash(String),
    Key(String),
    Channel(String),
    AddCategory(String),
    RemoveCategory(String),
    AddCommand(String),
    RemoveCommand(String),
    Selector(Vec<Self>),
    Other(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub flags: Vec<Rule>,
    pub hashes: Vec<Rule>,
    pub commands: Vec<Rule>,
    pub keys: Vec<Rule>,
    pub channels: Vec<Rule>,
    pub selectors: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acl {
    pub user: String,
    pub access: Access,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn rules(user: &str, password: &SecretString) -> Held {
    let hash = hex::encode(Hash::hash(password.expose_secret().as_bytes()));
    let removed = ["admin", "dangerous"].map(|category| Rule::RemoveCategory(category.to_owned()));
    let commands = iter::chain([Rule::AddCategory("all".to_owned())], removed).chain([Rule::AddCommand("info".to_owned())]).collect();
    let pattern = format!("{user}:*");
    let (keys, channels) = (vec![Rule::Key(pattern.clone())], vec![Rule::Channel(pattern)]);
    Held { flags: vec![Rule::On], hashes: vec![Rule::Hash(hash)], commands, keys, channels, selectors: Vec::new() }
}

#[must_use]
pub fn users(wanted: &[(&str, &SecretString)], observed: &BTreeMap<String, Held>) -> Vec<Acl> {
    fn set(rules: &[Rule]) -> BTreeSet<&Rule> { rules.iter().collect() }
    let current = |stated: &Held, held: &Held| {
        let Held { flags, hashes, commands, keys, channels, selectors } = held;
        let stated_rules = [&stated.flags, &stated.hashes, &stated.keys, &stated.channels, &stated.selectors];
        iter::zip([flags, hashes, keys, channels, selectors], stated_rules).all(|(read, asked)| set(read) == set(asked)) && *commands == stated.commands
    };
    let asked = wanted.iter().map(|(user, password)| (*user, rules(user, password))).collect::<BTreeMap<_, _>>();
    let joined = asked.into_iter().merge_join_by(observed, |(user, _), (held, _)| (*user).cmp(held.as_str()));
    let changed = joined.filter_map(|pair| match pair {
        EitherOrBoth::Left((user, _)) => Some(Acl { user: user.to_owned(), access: Access::Set }),
        EitherOrBoth::Both((user, stated), (_, held)) => (!current(&stated, held)).then(|| Acl { user: user.to_owned(), access: Access::Set }),
        EitherOrBoth::Right((user, held)) => (!held.flags.contains(&Rule::Off)).then(|| Acl { user: user.clone(), access: Access::Off }),
    });
    changed.collect()
}

pub async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Vec<Acl>, NEVec<SharesError>> {
    fn ruled(read: Vec<redis::acl::Rule>) -> Vec<Rule> {
        read.into_iter()
            .map(|rule| match rule {
                redis::acl::Rule::On => Rule::On,
                redis::acl::Rule::Off => Rule::Off,
                redis::acl::Rule::AllKeys => Rule::AllKeys,
                redis::acl::Rule::AllCommands => Rule::AllCommands,
                redis::acl::Rule::NoPass => Rule::NoPass,
                redis::acl::Rule::AddHashedPass(hash) => Rule::Hash(hash),
                redis::acl::Rule::Pattern(pattern) => Rule::Key(pattern),
                redis::acl::Rule::Channel(pattern) => Rule::Channel(pattern),
                redis::acl::Rule::AddCategory(category) => Rule::AddCategory(category),
                redis::acl::Rule::RemoveCategory(category) => Rule::RemoveCategory(category),
                redis::acl::Rule::AddCommand(command) => Rule::AddCommand(command),
                redis::acl::Rule::RemoveCommand(command) => Rule::RemoveCommand(command),
                redis::acl::Rule::Selector(inner) => Rule::Selector(ruled(inner)),
                redis::acl::Rule::Other(word) => Rule::Other(word),
                written => Rule::Other(String::from_utf8_lossy(&written.to_redis_args().concat()).into_owned()),
            })
            .collect()
    }
    let kept = wanted.iter().map(|asked| instance.kept(asked.spelling, Generated::Password).map(|password| (asked.spelling, password)));
    let (reached, admin) = (Validated::from(instance.port(PORT)), Validated::from(instance.secret(Generated::Password)));
    let (port, password, stated) = reached.map3(admin, kept.collect::<Validated<Vec<_>, _>>(), |port, password, stated| (port, password, stated)).ok()?;
    let connection = connected(port, password).await?;
    let shared = &connection;
    let read = stream::iter(instance.spellings(wanted)).map(async move |user| {
        let info = shared.clone().acl_getuser(user).await.map_err(failed(user, "ACL GETUSER"))?;
        let held = info.map(|found| Held {
            flags: ruled(found.flags),
            hashes: ruled(found.passwords),
            commands: ruled(found.commands),
            keys: ruled(found.keys),
            channels: ruled(found.channels),
            selectors: ruled(found.selectors),
        });
        Ok::<_, SharesError>(held.map(|rules| (user.to_owned(), rules)))
    });
    let observed = read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
    Ok(users(&stated, &observed.into_iter().flatten().collect()))
}

pub async fn carried(instance: &Instance<'_>, steps: &[Acl]) -> Result<(), NEVec<SharesError>> {
    fn stated(rule: Rule) -> redis::acl::Rule {
        match rule {
            Rule::On => redis::acl::Rule::On,
            Rule::Off => redis::acl::Rule::Off,
            Rule::AllKeys => redis::acl::Rule::AllKeys,
            Rule::AllCommands => redis::acl::Rule::AllCommands,
            Rule::NoPass => redis::acl::Rule::NoPass,
            Rule::Hash(hash) => redis::acl::Rule::AddHashedPass(hash),
            Rule::Key(pattern) => redis::acl::Rule::Pattern(pattern),
            Rule::Channel(pattern) => redis::acl::Rule::Channel(pattern),
            Rule::AddCategory(category) => redis::acl::Rule::AddCategory(category),
            Rule::RemoveCategory(category) => redis::acl::Rule::RemoveCategory(category),
            Rule::AddCommand(command) => redis::acl::Rule::AddCommand(command),
            Rule::RemoveCommand(command) => redis::acl::Rule::RemoveCommand(command),
            Rule::Selector(inner) => redis::acl::Rule::Selector(inner.into_iter().map(stated).collect()),
            Rule::Other(word) => redis::acl::Rule::Other(word),
        }
    }
    let prepared = steps.iter().map(|Acl { user, access }| match access {
        Access::Set => instance.kept(user, Generated::Password).map(|password| {
            let Held { flags, hashes, commands, keys, channels, selectors } = rules(user, password);
            let words = iter::chain([redis::acl::Rule::Reset], [flags, hashes, keys, channels, commands, selectors].into_iter().flatten().map(stated)).collect::<Vec<_>>();
            (user, Cmd::acl_setuser_rules(user.as_str(), &words))
        }),
        Access::Off => Ok((user, Cmd::acl_setuser_rules(user.as_str(), &[redis::acl::Rule::Off]))),
    });
    let (reached, admin) = (Validated::from(instance.port(PORT)), Validated::from(instance.secret(Generated::Password)));
    let (port, password, sent) = reached.map3(admin, prepared.collect::<Validated<Vec<_>, _>>(), |port, password, sent| (port, password, sent)).ok()?;
    let mut connection = connected(port, password).await?;
    for (user, call) in sent {
        call.exec_async(&mut connection).await.map_err(failed(user, "ACL SETUSER"))?;
    }
    Cmd::acl_save().exec_async(&mut connection).await.map_err(failed(ADMIN, "ACL SAVE"))?;
    Ok(())
}

async fn connected(port: NonZero<u16>, password: &SecretString) -> Result<MultiplexedConnection, SharesError> {
    let settings = RedisConnectionInfo::default().set_username(ADMIN).set_password(password.expose_secret());
    let config = AsyncConnectionConfig::new().set_connection_timeout(Some(TIMEOUT)).set_response_timeout(Some(TIMEOUT));
    let client = ConnectionAddr::Tcp(Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info().and_then(|info| Client::open(info.set_redis_settings(settings)));
    let reached = match client {
        Ok(opened) => opened.get_multiplexed_async_connection_with_config(&config).await,
        Err(refused) => Err(refused),
    };
    reached.map_err(|source| match source.kind() {
        ErrorKind::AuthenticationFailed => failed(ADMIN, "AUTH")(source),
        _ if source.is_timeout() => SharesError::Stalled { call: Call::Probe { port }, within: TIMEOUT },
        _ => SharesError::Connect { call: Call::Probe { port }, source: io::Error::other(source) },
    })
}

fn failed(user: &str, command: &'static str) -> impl Fn(RedisError) -> SharesError {
    let user = user.to_owned();
    move |source| {
        let call = Call::Valkey { user: user.clone(), command };
        if source.is_timeout() { SharesError::Stalled { call, within: TIMEOUT } } else { SharesError::Valkey { call, source } }
    }
}
