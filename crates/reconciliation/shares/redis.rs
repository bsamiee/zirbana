use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use redis::acl::{AclInfo, Rule};
use redis::aio::MultiplexedConnection;
use redis::{AsyncTypedCommands, Client, Cmd, ConnectionAddr, ErrorKind, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisError, Value};
use secrecy::{ExposeSecret, SecretString};

use crate::error::{Call, SharesError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Set,
    Delete,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const ADMIN: &str = "default";
// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
pub struct User {
    pub flags: Vec<Rule>,
    pub passwords: Vec<Rule>,
    pub commands: Vec<Rule>,
    pub keys: Vec<Rule>,
    pub channels: Vec<Rule>,
    pub selectors: Vec<Rule>,
    pub databases: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub user: String,
    pub access: Access,
}

#[derive(Debug)]
pub struct Application<'plan> {
    pub users: Vec<(&'plan str, Result<(), SharesError>)>,
    pub saved: Result<(), SharesError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn rules(user: &str, password: &SecretString) -> User {
    let hash = hex::encode(Hash::hash(password.expose_secret().as_bytes()));
    let removed = ["admin", "dangerous"].map(|category| Rule::RemoveCategory(category.to_owned()));
    let global = ["scan", "randomkey", "dbsize", "pubsub", "client|tracking", "function", "script|flush", "script|kill"].map(|command| Rule::RemoveCommand(command.to_owned()));
    let commands = iter::chain([Rule::AddCategory("all".to_owned())], removed).chain(global).chain([Rule::AddCommand("info".to_owned())]).collect();
    let pattern = user.chars().flat_map(|character| ['\\', character].into_iter().skip(usize::from(!matches!(character, '\\' | '*' | '?' | '[' | ']')))).collect::<String>();
    let pattern = format!("{pattern}:*");
    let (keys, channels) = (vec![Rule::Pattern(pattern.clone())], vec![Rule::Channel(pattern)]);
    User { flags: vec![Rule::On], passwords: vec![Rule::AddHashedPass(hash)], commands, keys, channels, selectors: Vec::new(), databases: Some("db=0".to_owned()), roles: Vec::new() }
}

#[must_use]
pub fn plan(user: &str, password: Option<&SecretString>, observed: Option<&User>) -> Option<Change> {
    let current = |stated: &User, held: &User| {
        let User { flags, passwords, commands, keys, channels, selectors, databases, roles } = held;
        let stated_rules = [&stated.flags, &stated.passwords, &stated.keys, &stated.channels, &stated.selectors];
        let alike = |read: &[Rule], asked: &[Rule]| read.iter().all(|rule| asked.contains(rule)) && asked.iter().all(|rule| read.contains(rule));
        iter::zip([flags, passwords, keys, channels, selectors], stated_rules).all(|(read, asked)| alike(read, asked))
            && *commands == stated.commands
            && (databases.is_none() || *databases == stated.databases)
            && roles.is_empty()
    };
    let access = match (user, password, observed) {
        (ADMIN, _, _) => return None,
        (_, Some(_), None) => Access::Set,
        (_, Some(password), Some(held)) if !current(&rules(user, password), held) => Access::Set,
        (_, None, Some(_)) => Access::Delete,
        _ => return None,
    };
    Some(Change { user: user.to_owned(), access })
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

impl Server {
    pub async fn observe<'users>(&self, users: impl IntoIterator<Item = &'users str>, bound: NonZero<usize>) -> BTreeMap<&'users str, Result<Option<User>, SharesError>> {
        let read = async |user: &str| {
            let mut reader = self.0.clone();
            let answer = Cmd::acl_getuser(user).query_async::<Option<Value>>(&mut reader).await.map_err(failed(user, "ACL GETUSER"))?;
            answer
                .map(|info| {
                    let parsed = || {
                        let AclInfo { flags, passwords, commands, keys, channels, selectors, .. } = AclInfo::from_redis_value_ref(&info)?;
                        let flags = flags.into_iter().filter(|flag| !matches!(flag, Rule::Other(value) if value == "sanitize-payload")).collect();
                        let mut fields = BTreeMap::<String, Value>::from_redis_value(info)?;
                        let databases = fields.remove("databases").map(String::from_redis_value).transpose()?;
                        let roles = fields.remove("roles").map(Vec::<String>::from_redis_value).transpose()?.unwrap_or_default();
                        Ok::<_, redis::ParsingError>(User { flags, passwords, commands, keys, channels, selectors, databases, roles })
                    };
                    parsed().map_err(|source| failed(user, "ACL GETUSER")(source.into()))
                })
                .transpose()
        };
        stream::iter(users).map(async |user| (user, read(user).await)).buffer_unordered(bound.get()).collect().await
    }

    pub async fn apply<'plan, 'credentials>(&self, steps: &'plan [Change], password: impl Fn(&str) -> Result<&'credentials SecretString, SharesError>) -> Result<Application<'plan>, SharesError> {
        let mut connection = self.0.clone();
        let database_rules = match steps.iter().any(|change| change.access == Access::Set) {
            true => Cmd::acl_getuser(ADMIN).query_async::<BTreeMap<String, Value>>(&mut connection).await.map_err(failed(ADMIN, "ACL GETUSER"))?.contains_key("databases"),
            false => false,
        };
        let execute = async |Change { user, access }: &'plan Change| {
            let mut writer = connection.clone();
            (user != ADMIN).then_some(()).ok_or(SharesError::RedisAdmin)?;
            match access {
                Access::Set => {
                    let User { flags, passwords, commands, keys, channels, selectors, databases, roles: _ } = rules(user, password(user)?);
                    let scoped = databases.filter(|_| database_rules).into_iter().flat_map(|database| [Rule::Other("resetdbs".to_owned()), Rule::Other(database)]);
                    let words = [Rule::Reset, Rule::ResetChannels].into_iter().chain(scoped).chain([flags, passwords, keys, channels, commands, selectors].into_iter().flatten()).collect::<Vec<_>>();
                    writer.acl_setuser_rules(user, &words).await.map_err(failed(user, "ACL SETUSER"))
                }
                Access::Delete => writer.acl_deluser(&[user]).await.map(drop).map_err(failed(user, "ACL DELUSER")),
            }
        };
        let users = stream::iter(steps).then(async |change| (change.user.as_str(), execute(change).await)).collect().await;
        let saved = connection.acl_save().await.map_err(failed(ADMIN, "ACL SAVE"));
        Ok(Application { users, saved })
    }

    pub async fn connect(port: NonZero<u16>, password: &SecretString) -> Result<Self, SharesError> {
        let settings = RedisConnectionInfo::default().set_username(ADMIN).set_password(password.expose_secret());
        let client = ConnectionAddr::Tcp(Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info().and_then(|info| Client::open(info.set_redis_settings(settings)));
        let reached = match client {
            Ok(opened) => opened.get_multiplexed_async_connection().await,
            Err(refused) => Err(refused),
        };
        reached.map(Self).map_err(|source| match source.kind() {
            ErrorKind::AuthenticationFailed => failed(ADMIN, "AUTH")(source),
            _ => SharesError::Redis { call: Call::Probe { port }, source },
        })
    }
}

fn failed(user: &str, command: &'static str) -> impl Fn(RedisError) -> SharesError {
    let user = user.to_owned();
    move |source| SharesError::Redis { call: Call::Redis { user: user.clone(), command }, source }
}
