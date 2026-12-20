use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::BTreeMap;

use futures::future::join;
use redis::acl::Rule;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Client, Cmd, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError, ToRedisArgs, Value};
use secrecy::{ExposeSecret, SecretString};
use validated::Validated;
use zirbana_document::catalog::redis::acl_password_hash;

use crate::error::{Call, ShareFailure};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ADMIN: &str = "default";
const DISCOVERY: [&str; 5] = ["ts.queryindex", "ts.querylabels", "ts.mget", "ts.mrange", "ts.mrevrange"];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    #[non_exhaustive]
    Set { user: String, rules: Vec<Rule> },
    #[non_exhaustive]
    Delete { user: String },
}

pub struct Users {
    entries: BTreeMap<Vec<u8>, Vec<u8>>,
    discovery: Vec<&'static str>,
}

impl fmt::Debug for Users {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Users").field("count", &self.entries.len()).field("discovery", &self.discovery).finish() }
}

#[derive(Debug)]
pub struct Application<'changes> {
    pub users: Vec<(&'changes str, Result<(), ShareFailure>)>,
    pub saved: Result<(), ShareFailure>,
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Users {
    #[must_use]
    pub fn new(entries: impl IntoIterator<Item = Vec<u8>>, commands: &[String]) -> Self {
        let entries = entries
            .into_iter()
            .filter_map(|line| {
                let mut entry = line.strip_prefix(b"user ")?.splitn(2, |&byte| byte == b' ');
                Some((entry.next()?.to_vec(), entry.next()?.to_vec()))
            })
            .collect();
        let discovery = DISCOVERY.into_iter().filter(|command| commands.iter().any(|listed| listed.eq_ignore_ascii_case(command))).collect();
        Self { entries, discovery }
    }

    #[must_use]
    pub fn plan(&self, user: &str, password: Option<&SecretString>) -> Option<Change> {
        match (user, password, self.entries.get(user.as_bytes())) {
            (ADMIN, ..) | (_, None, None) => None,
            (_, None, Some(_)) => Some(Change::Delete { user: user.to_owned() }),
            (_, Some(password), entry) => {
                let held = entry.into_iter().flat_map(|words| words.split(|&byte| byte == b' ').enumerate()).filter_map(|(index, word)| (index != 1 || word != b"sanitize-payload").then_some(word));
                let rules = rules(user, password, &self.discovery);
                held.ne(rules.iter().flat_map(ToRedisArgs::to_redis_args)).then(|| Change::Set { user: user.to_owned(), rules })
            }
        }
    }
}

fn rules(user: &str, password: &SecretString, discovery: &[&str]) -> Vec<Rule> {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    let pattern = escaped.chain([':', '*']).collect::<String>();
    let scope = [Rule::On, Rule::AddHashedPass(acl_password_hash(password)), Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern), Rule::RemoveCategory("all".to_owned())];
    let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
    let global = ["scan", "randomkey", "dbsize", "pubsub", "client|tracking", "function", "script"].map(|command| Rule::RemoveCommand(command.to_owned()));
    let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
    let indexed = discovery.iter().map(|&command| Rule::RemoveCommand(command.to_owned()));
    scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).chain(indexed).collect()
}

fn failed(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> ShareFailure { move |source| ShareFailure::Redis { call: Call::Redis { user: user.to_owned(), command }, source } }

fn settled(user: &str, command: &'static str, reply: Value, accepted: fn(&Value) -> bool) -> Result<(), ShareFailure> {
    let valid = accepted(&reply);
    match (valid, reply) {
        (true, _) => Ok(()),
        (false, Value::ServerError(source)) => Err(failed(user, command)(source.into())),
        (false, _) => Err(failed(user, command)((ErrorKind::UnexpectedReturnType, "EXEC returned an unexpected ACL reply").into())),
    }
}

impl Server {
    pub async fn connect(port: NonZero<u16>, password: &SecretString, timeout: Duration) -> Result<Self, ShareFailure> {
        let opened = async {
            let address = (Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info()?;
            let settings = RedisConnectionInfo::default().set_username(ADMIN).set_password(password.expose_secret());
            let client = Client::open(address.set_redis_settings(settings))?;
            client.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout))).await
        };
        opened.await.map(Self).map_err(|source| match source.kind() {
            ErrorKind::AuthenticationFailed => failed(ADMIN, "AUTH")(source),
            _ => ShareFailure::Redis { call: Call::Probe { port }, source },
        })
    }

    pub async fn observe(&self) -> Result<Users, ShareFailure> {
        let users = async { Cmd::acl_list().query_async::<Vec<Vec<u8>>>(&mut self.0.clone()).await.map_err(failed(ADMIN, "ACL LIST")) };
        let commands = async { redis::cmd("COMMAND").arg(("LIST", "FILTERBY", "PATTERN", "ts.*")).query_async::<Vec<String>>(&mut self.0.clone()).await.map_err(failed(ADMIN, "COMMAND LIST")) };
        let (users, commands) = join(users, commands).await;
        Validated::from(users).map2(Validated::from(commands), |users, commands| Users::new(users, &commands)).ok().map_err(ShareFailure::independent)
    }

    pub async fn apply<'changes>(&self, changes: &'changes [Change]) -> Result<Application<'changes>, ShareFailure> {
        let mut batch = redis::pipe();
        batch.atomic();
        for change in changes {
            match change {
                Change::Set { user, rules } => batch.acl_setuser(user).arg(Rule::Reset).arg(rules),
                Change::Delete { user } => batch.acl_deluser(&[user]),
            };
        }
        batch.acl_save();
        let mut exec = self.0.clone().send_packed_commands(&batch, batch.len() + 1, 1).await.map_err(failed(ADMIN, "EXEC"))?;
        let count = exec.len();
        let mut replies = match (count, exec.pop()) {
            (1, Some(Value::Array(replies))) => replies,
            (1, Some(Value::ServerError(source))) => return Err(failed(ADMIN, "EXEC")(source.into())),
            _ => return Err(failed(ADMIN, "EXEC")((ErrorKind::UnexpectedReturnType, "EXEC did not return an array of replies").into())),
        };
        let saved = replies
            .pop()
            .filter(|_| replies.len() == changes.len())
            .ok_or_else(|| failed(ADMIN, "EXEC")((ErrorKind::UnexpectedReturnType, "EXEC did not return one reply per ACL command").into()))?;
        let saved = settled(ADMIN, "ACL SAVE", saved, |reply| matches!(reply, Value::Okay));
        let users = iter::zip(changes, replies)
            .map(|(change, reply)| match change {
                Change::Set { user, .. } => (user.as_str(), settled(user, "ACL SETUSER", reply, |reply| matches!(reply, Value::Okay))),
                Change::Delete { user } => (user.as_str(), settled(user, "ACL DELUSER", reply, |reply| matches!(reply, Value::Int(0 | 1)))),
            })
            .collect();
        Ok(Application { users, saved })
    }
}
