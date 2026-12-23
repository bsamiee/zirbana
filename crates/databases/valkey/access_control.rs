use core::{fmt, iter};
use std::collections::BTreeMap;

use futures::future::join;
use redis::acl::Rule;
use redis::{Cmd, ErrorKind, ToRedisArgs, Value};
use secrecy::{ExposeSecret, SecretString};
use validated::Validated;

use crate::connection::{ADMINISTRATOR, Server};
use crate::errors::{ValkeyError, command_error};

// --- [VALUES] --------------------------------------------------------------------------

const TIME_SERIES_DISCOVERY: [&str; 5] = ["ts.queryindex", "ts.querylabels", "ts.mget", "ts.mrange", "ts.mrevrange"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum AccessChange {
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
pub struct AccessOutcome<'changes> {
    pub users: Vec<(&'changes str, Result<(), ValkeyError>)>,
    pub saved: Result<(), ValkeyError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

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
        let discovery = TIME_SERIES_DISCOVERY.into_iter().filter(|command| commands.iter().any(|listed| listed.eq_ignore_ascii_case(command))).collect();
        Self { entries, discovery }
    }

    #[must_use]
    pub fn plan(&self, user: &str, password: Option<&SecretString>) -> Option<AccessChange> {
        match (user, password, self.entries.get(user.as_bytes())) {
            (ADMINISTRATOR, ..) | (_, None, None) => None,
            (_, None, Some(_)) => Some(AccessChange::Delete { user: user.to_owned() }),
            (_, Some(password), entry) => {
                let held = entry.into_iter().flat_map(|words| words.split(|&byte| byte == b' ').enumerate()).filter_map(|(index, word)| (index != 1 || word != b"sanitize-payload").then_some(word));
                let rules = rules(user, password, &self.discovery);
                held.ne(rules.iter().flat_map(ToRedisArgs::to_redis_args)).then(|| AccessChange::Set { user: user.to_owned(), rules })
            }
        }
    }
}

fn rules(user: &str, password: &SecretString, discovery: &[&str]) -> Vec<Rule> {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    let pattern = escaped.chain([':', '*']).collect::<String>();
    let scope = [Rule::On, Rule::AddHashedPass(password_hash(password)), Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern), Rule::RemoveCategory("all".to_owned())];
    let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
    let global = ["scan", "randomkey", "dbsize", "pubsub", "client|tracking", "function", "script"].map(|command| Rule::RemoveCommand(command.to_owned()));
    let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
    let indexed = discovery.iter().map(|&command| Rule::RemoveCommand(command.to_owned()));
    scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).chain(indexed).collect()
}

// --- [EXECUTION]

impl Server {
    pub async fn observe(&self) -> Result<Users, ValkeyError> {
        let users = async { Cmd::acl_list().query_async::<Vec<Vec<u8>>>(&mut self.0.clone()).await.map_err(command_error(ADMINISTRATOR, "ACL LIST")) };
        let commands =
            async { redis::cmd("COMMAND").arg(("LIST", "FILTERBY", "PATTERN", "ts.*")).query_async::<Vec<String>>(&mut self.0.clone()).await.map_err(command_error(ADMINISTRATOR, "COMMAND LIST")) };
        let (users, commands) = join(users, commands).await;
        Validated::from(users).map2(Validated::from(commands), |users, commands| Users::new(users, &commands)).ok().map_err(ValkeyError::Independent)
    }

    pub async fn apply<'changes>(&self, changes: &'changes [AccessChange]) -> Result<AccessOutcome<'changes>, ValkeyError> {
        let mut batch = redis::pipe();
        batch.atomic();
        for change in changes {
            match change {
                AccessChange::Set { user, rules } => batch.acl_setuser(user).arg(Rule::Reset).arg(rules),
                AccessChange::Delete { user } => batch.acl_deluser(&[user]),
            };
        }
        batch.acl_save();
        let mut exec = self.0.clone().send_packed_commands(&batch, batch.len() + 1, 1).await.map_err(command_error(ADMINISTRATOR, "EXEC"))?;
        let count = exec.len();
        let mut replies = match (count, exec.pop()) {
            (1, Some(Value::Array(replies))) => replies,
            (1, Some(Value::ServerError(source))) => return Err(command_error(ADMINISTRATOR, "EXEC")(source.into())),
            _ => return Err(command_error(ADMINISTRATOR, "EXEC")((ErrorKind::UnexpectedReturnType, "EXEC did not return an array of replies").into())),
        };
        let saved = replies
            .pop()
            .filter(|_| replies.len() == changes.len())
            .ok_or_else(|| command_error(ADMINISTRATOR, "EXEC")((ErrorKind::UnexpectedReturnType, "EXEC did not return one reply per ACL command").into()))?;
        let saved = require_reply(ADMINISTRATOR, "ACL SAVE", saved, |reply| matches!(reply, Value::Okay));
        let users = iter::zip(changes, replies)
            .map(|(change, reply)| match change {
                AccessChange::Set { user, .. } => (user.as_str(), require_reply(user, "ACL SETUSER", reply, |reply| matches!(reply, Value::Okay))),
                AccessChange::Delete { user } => (user.as_str(), require_reply(user, "ACL DELUSER", reply, |reply| matches!(reply, Value::Int(0 | 1)))),
            })
            .collect();
        Ok(AccessOutcome { users, saved })
    }
}

fn require_reply(user: &str, command: &'static str, reply: Value, accepted: fn(&Value) -> bool) -> Result<(), ValkeyError> {
    let valid = accepted(&reply);
    match (valid, reply) {
        (true, _) => Ok(()),
        (false, Value::ServerError(source)) => Err(command_error(user, command)(source.into())),
        (false, _) => Err(command_error(user, command)((ErrorKind::UnexpectedReturnType, "EXEC returned an unexpected ACL reply").into())),
    }
}

fn password_hash(password: &SecretString) -> String { hex::encode(hmac_sha256::Hash::hash(password.expose_secret().as_bytes())) }
