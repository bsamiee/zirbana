use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::io;

use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use redis::acl::Rule;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, AsyncTypedCommands as _, Client, Cmd, ConnectionAddr, ErrorKind, IntoConnectionInfo as _, RedisConnectionInfo, RedisError, ToRedisArgs as _};
use secrecy::{ExposeSecret as _, SecretString};
use validated::Validated;
use zirbana_catalog::{Member, ports};
use zirbana_planner::share::{self, Access, Acl, Held, Wanted, rules, users};
use zirbana_types::Generated;

use super::{Instance, TIMEOUT};
use crate::{Call, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ADMIN: &str = "default";
const PORT: NonZero<u16> = {
    let [port] = *ports(Member::Valkey).as_array().unwrap();
    port
};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Vec<Acl>, NEVec<DriverError>> {
    fn ruled(read: Vec<Rule>) -> Vec<share::Rule> {
        read.into_iter()
            .map(|rule| match rule {
                Rule::On => share::Rule::On,
                Rule::Off => share::Rule::Off,
                Rule::AllKeys => share::Rule::AllKeys,
                Rule::AllCommands => share::Rule::AllCommands,
                Rule::NoPass => share::Rule::NoPass,
                Rule::AddHashedPass(hash) => share::Rule::Hash(hash),
                Rule::Pattern(pattern) => share::Rule::Key(pattern),
                Rule::Channel(pattern) => share::Rule::Channel(pattern),
                Rule::AddCategory(category) => share::Rule::AddCategory(category),
                Rule::RemoveCategory(category) => share::Rule::RemoveCategory(category),
                Rule::AddCommand(command) => share::Rule::AddCommand(command),
                Rule::RemoveCommand(command) => share::Rule::RemoveCommand(command),
                Rule::Selector(inner) => share::Rule::Selector(ruled(inner)),
                Rule::Other(word) => share::Rule::Other(word),
                written => share::Rule::Other(String::from_utf8_lossy(&written.to_redis_args().concat()).into_owned()),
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
        Ok::<_, DriverError>(held.map(|rules| (user.to_owned(), rules)))
    });
    let observed = read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
    Ok(users(&stated, &observed.into_iter().flatten().collect()))
}

pub(super) async fn carried(instance: &Instance<'_>, steps: &[Acl]) -> Result<(), NEVec<DriverError>> {
    fn stated(rule: share::Rule) -> Rule {
        match rule {
            share::Rule::On => Rule::On,
            share::Rule::Off => Rule::Off,
            share::Rule::AllKeys => Rule::AllKeys,
            share::Rule::AllCommands => Rule::AllCommands,
            share::Rule::NoPass => Rule::NoPass,
            share::Rule::Hash(hash) => Rule::AddHashedPass(hash),
            share::Rule::Key(pattern) => Rule::Pattern(pattern),
            share::Rule::Channel(pattern) => Rule::Channel(pattern),
            share::Rule::AddCategory(category) => Rule::AddCategory(category),
            share::Rule::RemoveCategory(category) => Rule::RemoveCategory(category),
            share::Rule::AddCommand(command) => Rule::AddCommand(command),
            share::Rule::RemoveCommand(command) => Rule::RemoveCommand(command),
            share::Rule::Selector(inner) => Rule::Selector(inner.into_iter().map(stated).collect()),
            share::Rule::Other(word) => Rule::Other(word),
        }
    }
    let prepared = steps.iter().map(|Acl { user, access }| match access {
        Access::Set => instance.kept(user, Generated::Password).map(|password| {
            let Held { flags, hashes, commands, keys, channels, selectors } = rules(user, password);
            let words = iter::chain([Rule::Reset], [flags, hashes, keys, channels, commands, selectors].into_iter().flatten().map(stated)).collect::<Vec<_>>();
            (user, Cmd::acl_setuser_rules(user.as_str(), &words))
        }),
        Access::Off => Ok((user, Cmd::acl_setuser_rules(user.as_str(), &[Rule::Off]))),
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

async fn connected(port: NonZero<u16>, password: &SecretString) -> Result<MultiplexedConnection, DriverError> {
    let settings = RedisConnectionInfo::default().set_username(ADMIN).set_password(password.expose_secret());
    let config = AsyncConnectionConfig::new().set_connection_timeout(Some(TIMEOUT)).set_response_timeout(Some(TIMEOUT));
    let client = ConnectionAddr::Tcp(Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info().and_then(|info| Client::open(info.set_redis_settings(settings)));
    let reached = match client {
        Ok(opened) => opened.get_multiplexed_async_connection_with_config(&config).await,
        Err(refused) => Err(refused),
    };
    reached.map_err(|source| match source.kind() {
        ErrorKind::AuthenticationFailed => failed(ADMIN, "AUTH")(source),
        _ if source.is_timeout() => DriverError::Stalled { call: Call::Probe { port }, within: TIMEOUT },
        _ => DriverError::Connect { call: Call::Probe { port }, source: io::Error::other(source) },
    })
}

fn failed(user: &str, command: &'static str) -> impl Fn(RedisError) -> DriverError {
    let user = user.to_owned();
    move |source| {
        let call = Call::Valkey { user: user.clone(), command };
        if source.is_timeout() { DriverError::Stalled { call, within: TIMEOUT } } else { DriverError::Valkey { call, source } }
    }
}
