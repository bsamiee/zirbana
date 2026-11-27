use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;

use futures::future;
use nonempty_collections::NEVec;
use redis::acl::{AclInfo, Rule};
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, AsyncTypedCommands as _, Client, Cmd, ConnectionAddr, IntoConnectionInfo as _, RedisConnectionInfo, RedisError, ToRedisArgs as _};
use secrecy::{ExposeSecret as _, SecretString};
use validated::Validated;
use zirbana_catalog::{Member, ports};
use zirbana_planner::share::{Access, Acl, User, Wanted, rules, users};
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

pub(super) async fn planned(instance: &Instance<'_>, wanted: &[Wanted<'_>]) -> Result<Vec<Acl>, NEVec<DriverError>> {
    let kept = instance.spellings(wanted).into_iter().map(|user| instance.kept(user, Generated::Password).map(|password| (user, rules(user, password))));
    let (reached, admin) = (Validated::from(instance.port(PORT)), Validated::from(instance.secret(Generated::Password)));
    let (port, password, stated) = reached.map3(admin, kept.collect::<Validated<Vec<_>, _>>(), |port, password, stated| (port, password, stated)).ok()?;
    let connection = connected(port, password).await?;
    let shared = &connection;
    let read = future::join_all(stated.into_iter().map(async move |(user, words)| {
        let info = shared.clone().acl_getuser(user).await.map_err(failed(user, "ACL GETUSER"))?;
        let state = match info {
            None => None,
            Some(AclInfo { flags, .. }) if flags.contains(&Rule::Off) => Some(User::Off),
            Some(AclInfo { flags, passwords: hashes, commands, keys, channels, selectors, .. }) => {
                let described = [flags, hashes, keys, channels, commands, selectors].into_iter().flatten().flat_map(|rule| rule.to_redis_args());
                Some(if described.eq(words.iter().map(String::as_bytes)) { User::Current } else { User::Stale })
            }
        };
        Ok::<_, DriverError>(state.map(|held| (user.to_owned(), held)))
    }))
    .await;
    let observed = read.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
    let asked = wanted.iter().map(|share| share.spelling).collect::<Vec<_>>();
    Ok(users(&asked, &observed.into_iter().flatten().collect()))
}

pub(super) async fn carried(instance: &Instance<'_>, steps: &[Acl]) -> Result<(), NEVec<DriverError>> {
    let prepared = steps.iter().map(|Acl { user, access }| match access {
        Access::Set => instance.kept(user, Generated::Password).map(|password| {
            let words = iter::chain([Rule::Reset], rules(user, password).into_iter().map(Rule::Other)).collect::<Vec<_>>();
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

async fn connected(port: u16, password: &SecretString) -> Result<MultiplexedConnection, DriverError> {
    let login = failed(ADMIN, "AUTH");
    let settings = RedisConnectionInfo::default().set_username(ADMIN).set_password(password.expose_secret());
    let config = AsyncConnectionConfig::new().set_connection_timeout(Some(TIMEOUT)).set_response_timeout(Some(TIMEOUT));
    let client = ConnectionAddr::Tcp(Ipv4Addr::LOCALHOST.to_string(), port).into_connection_info().and_then(|info| Client::open(info.set_redis_settings(settings)));
    client.map_err(&login)?.get_multiplexed_async_connection_with_config(&config).await.map_err(login)
}

fn failed(user: &str, command: &'static str) -> impl Fn(RedisError) -> DriverError {
    let user = user.to_owned();
    move |source| {
        if source.is_timeout() { DriverError::Stalled { call: Call::Valkey { user: user.clone(), command }, within: TIMEOUT } } else { DriverError::Valkey { user: user.clone(), command, source } }
    }
}
