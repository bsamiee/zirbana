use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use itertools::{EitherOrBoth, Itertools};
use nonempty_collections::NEVec;
use redis::acl::{AclInfo, Rule};
use redis::aio::MultiplexedConnection;
use redis::{AsyncTypedCommands, Client, Cmd, ConnectionAddr, ErrorKind, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisError, Value};
use secrecy::{ExposeSecret, SecretString};
use validated::Validated;
use zirbana_document::{Generated, Member, ports};

use crate::{Call, Instance, SharesError, Wanted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Set,
    Delete,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const ADMIN: &str = "default";
const PORT: NonZero<u16> = {
    let [port] = *ports(Member::Valkey).as_array().unwrap();
    port
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub flags: Vec<Rule>,
    pub passwords: Vec<Rule>,
    pub commands: Vec<Rule>,
    pub keys: Vec<Rule>,
    pub channels: Vec<Rule>,
    pub selectors: Vec<Rule>,
    pub databases: String,
    pub roles: Vec<String>,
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
    let global = ["scan", "randomkey", "dbsize", "pubsub", "client|tracking", "function", "script|flush", "script|kill"].map(|command| Rule::RemoveCommand(command.to_owned()));
    let commands = iter::chain([Rule::AddCategory("all".to_owned())], removed).chain(global).chain([Rule::AddCommand("info".to_owned())]).collect();
    let pattern = user.chars().flat_map(|character| ['\\', character].into_iter().skip(usize::from(!matches!(character, '\\' | '*' | '?' | '[' | ']')))).collect::<String>();
    let pattern = format!("{pattern}:*");
    let (keys, channels) = (vec![Rule::Pattern(pattern.clone())], vec![Rule::Channel(pattern)]);
    Held { flags: vec![Rule::On], passwords: vec![Rule::AddHashedPass(hash)], commands, keys, channels, selectors: Vec::new(), databases: "db=0".to_owned(), roles: Vec::new() }
}

#[must_use]
pub fn users(wanted: &[(&str, &SecretString)], observed: &BTreeMap<String, Held>) -> Vec<Acl> {
    let current = |stated: &Held, held: &Held| {
        let Held { flags, passwords, commands, keys, channels, selectors, databases, roles } = held;
        let stated_rules = [&stated.flags, &stated.passwords, &stated.keys, &stated.channels, &stated.selectors];
        let alike = |read: &[Rule], asked: &[Rule]| read.iter().all(|rule| asked.contains(rule)) && asked.iter().all(|rule| read.contains(rule));
        iter::zip([flags, passwords, keys, channels, selectors], stated_rules).all(|(read, asked)| alike(read, asked))
            && *commands == stated.commands
            && *databases == stated.databases
            && roles.is_empty()
    };
    let asked = wanted.iter().map(|&(user, password)| (user, rules(user, password))).collect::<BTreeMap<_, _>>();
    let joined = asked.into_iter().merge_join_by(observed, |(user, _), (held, _)| (*user).cmp(held.as_str()));
    let changed = joined.filter_map(|pair| match pair {
        EitherOrBoth::Left((user, _)) => Some(Acl { user: user.to_owned(), access: Access::Set }),
        EitherOrBoth::Both((user, stated), (_, held)) => (!current(&stated, held)).then(|| Acl { user: user.to_owned(), access: Access::Set }),
        EitherOrBoth::Right((user, _)) => Some(Acl { user: user.clone(), access: Access::Delete }),
    });
    changed.collect()
}

pub async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Vec<Acl>, NEVec<SharesError>> {
    let kept = wanted.iter().map(|asked| instance.kept(asked.spelling, Generated::Password).map(|password| (asked.spelling, password)));
    let (reached, admin) = (Validated::from(instance.port(PORT)), Validated::from(instance.secret(Generated::Password)));
    let (port, password, stated) = reached.map3(admin, kept.collect::<Validated<Vec<_>, _>>(), |port, password, stated| (port, password, stated)).ok()?;
    let connection = connected(port, password).await?;
    let shared = &connection;
    let read = stream::iter(instance.spellings(wanted)).map(async move |user| {
        let mut reader = shared.clone();
        let answer = redis::cmd("ACL").arg(("GETUSER", user)).query_async::<Option<Value>>(&mut reader).await.map_err(failed(user, "ACL GETUSER"))?;
        answer
            .map(|info| {
                let parsed = || {
                    let AclInfo { flags, passwords, commands, keys, channels, selectors, .. } = AclInfo::from_redis_value_ref(&info)?;
                    let mut fields = BTreeMap::<String, Value>::from_redis_value(info)?;
                    let databases = String::from_redis_value(fields.remove("databases").unwrap_or(Value::Nil))?;
                    let roles = Vec::<String>::from_redis_value(fields.remove("roles").unwrap_or(Value::Nil))?;
                    Ok::<_, redis::ParsingError>((user.to_owned(), Held { flags, passwords, commands, keys, channels, selectors, databases, roles }))
                };
                parsed().map_err(|source| failed(user, "ACL GETUSER")(source.into()))
            })
            .transpose()
    });
    let observed = read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
    Ok(users(&stated, &observed.into_iter().flatten().collect()))
}

pub async fn carried(instance: &Instance<'_>, steps: &[Acl]) -> Result<(), NEVec<SharesError>> {
    let prepared = steps.iter().map(|Acl { user, access }| match access {
        Access::Set => instance.kept(user, Generated::Password).map(|password| {
            let Held { flags, passwords, commands, keys, channels, selectors, databases, roles: _ } = rules(user, password);
            let words = iter::chain(
                [Rule::Reset, Rule::ResetChannels, Rule::Other("resetdbs".to_owned()), Rule::Other(databases)],
                [flags, passwords, keys, channels, commands, selectors].into_iter().flatten(),
            )
            .collect::<Vec<_>>();
            (user, Some(Cmd::acl_setuser_rules(user, &words)))
        }),
        Access::Delete => Ok((user, None)),
    });
    let (reached, admin) = (Validated::from(instance.port(PORT)), Validated::from(instance.secret(Generated::Password)));
    let (port, password, sent) = reached.map3(admin, prepared.collect::<Validated<Vec<_>, _>>(), |port, password, sent| (port, password, sent)).ok()?;
    let mut connection = connected(port, password).await?;
    let shared = &connection;
    let outcomes = stream::iter(sent)
        .then(async move |(user, call)| {
            let mut writer = shared.clone();
            match call {
                Some(call) => call.exec_async(&mut writer).await.map_err(failed(user, "ACL SETUSER")),
                None => writer.acl_deluser(&[user]).await.map(drop).map_err(failed(user, "ACL DELUSER")),
            }
        })
        .collect::<Vec<_>>()
        .await;
    let saved = Cmd::acl_save().exec_async(&mut connection).await.map_err(failed(ADMIN, "ACL SAVE"));
    outcomes.into_iter().chain([saved]).collect::<Validated<(), _>>().ok()
}

async fn connected(port: NonZero<u16>, password: &SecretString) -> Result<MultiplexedConnection, SharesError> {
    let settings = RedisConnectionInfo::default().set_username(ADMIN).set_password(password.expose_secret());
    let client = ConnectionAddr::Tcp(Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info().and_then(|info| Client::open(info.set_redis_settings(settings)));
    let reached = match client {
        Ok(opened) => opened.get_multiplexed_async_connection().await,
        Err(refused) => Err(refused),
    };
    reached.map_err(|source| match source.kind() {
        ErrorKind::AuthenticationFailed => failed(ADMIN, "AUTH")(source),
        _ => SharesError::Valkey { call: Call::Probe { port }, source },
    })
}

fn failed(user: &str, command: &'static str) -> impl Fn(RedisError) -> SharesError {
    let user = user.to_owned();
    move |source| SharesError::Valkey { call: Call::Valkey { user: user.clone(), command }, source }
}
