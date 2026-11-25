//! The share users of a Valkey instance through `redis` at its loopback port, as its default user (decisions 262, 275, 279, 461, and 493).

use core::iter;
use std::collections::BTreeMap;

use redis::acl::{AclInfo, Rule};
use redis::aio::MultiplexedConnection;
use redis::{Client, ConnectionAddr, IntoConnectionInfo as _, RedisConnectionInfo, ToRedisArgs as _};
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_planner::share::{Acl, User, rules};

use crate::procedure::ShareError;

/// A Valkey instance as this computer reaches it: its loopback port and its default user's password.
#[derive(Debug, Clone, Copy)]
pub struct Address<'address> {
    pub port: u16,
    pub password: &'address SecretString,
}

/// The default user, which holds every command and writes every share user (decision 262).
const ADMIN: &str = "default";

/// A connection as the default user at `127.0.0.1:<port>`.
async fn connected(address: &Address<'_>) -> Result<MultiplexedConnection, ShareError> {
    let refused = |source| ShareError::Valkey { user: ADMIN.to_owned(), command: "AUTH", source };
    let info = ConnectionAddr::Tcp("127.0.0.1".to_owned(), address.port).into_connection_info().map_err(refused)?;
    let info = info.set_redis_settings(RedisConnectionInfo::default().set_username(ADMIN).set_password(address.password.expose_secret()));
    Client::open(info).map_err(refused)?.get_multiplexed_async_connection().await.map_err(refused)
}

/// Each of `users` that `ACL GETUSER` finds, read against its rules under its record's password.
///
/// A user is `Off` where its flags hold `off`, `Current` where its flags, password, keys, channels, and commands read back as `rules` of its
/// record's password with no selector, and `Stale` otherwise, a user whose record holds no password among them (decision 461).
pub async fn observed<'user>(address: &Address<'_>, users: impl IntoIterator<Item = &'user str>, passwords: &BTreeMap<String, SecretString>) -> Result<BTreeMap<String, User>, ShareError> {
    let mut connection = connected(address).await?;
    let mut observed = BTreeMap::new();
    for user in users {
        let read = redis::cmd("ACL").arg("GETUSER").arg(user).query_async::<Option<AclInfo>>(&mut connection).await;
        let Some(info) = read.map_err(|source| ShareError::Valkey { user: user.to_owned(), command: "GETUSER", source })? else { continue };
        let AclInfo { flags, passwords: hashes, commands, keys, channels, selectors, .. } = info;
        let state = if flags.contains(&Rule::Off) {
            User::Off
        } else {
            let described = [flags, hashes, keys, channels, commands, selectors].into_iter().flatten().flat_map(|rule| rule.to_redis_args());
            let described = described.map(|word| String::from_utf8_lossy(&word).into_owned()).collect::<Vec<_>>();
            let stated = passwords.get(user).map(|password| rules(user, password));
            if stated.as_ref() == Some(&described) { User::Current } else { User::Stale }
        };
        observed.insert(user.to_owned(), state);
    }
    Ok(observed)
}

/// Carries out each step of a plan in its order, each user set from its record's password.
pub async fn created(address: &Address<'_>, steps: &[Acl], passwords: &BTreeMap<String, SecretString>) -> Result<(), ShareError> {
    let mut connection = connected(address).await?;
    for step in steps {
        let (user, command, arguments) = match step {
            Acl::Set { user } => {
                let password = passwords.get(user).ok_or_else(|| ShareError::Unkept { name: user.clone() })?;
                (user.as_str(), "SETUSER", iter::chain([user.clone(), "reset".to_owned()], rules(user, password)).collect())
            }
            Acl::Off { user } => (user.as_str(), "SETUSER", vec![user.clone(), "off".to_owned()]),
            Acl::Save => (ADMIN, "SAVE", Vec::new()),
        };
        let sent = redis::cmd("ACL").arg(command).arg(&arguments).exec_async(&mut connection).await;
        sent.map_err(|source| ShareError::Valkey { user: user.to_owned(), command, source })?;
    }
    Ok(())
}
