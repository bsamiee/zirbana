use core::borrow::Borrow;
use core::{fmt, iter};
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use redis::acl::Rule;
use redis::{Cmd, RedisResult, ToRedisArgs, Value};
use secrecy::{ExposeSecret, SecretString};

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
    pub fn plan(&self, user: &str, passwords: &[&SecretString]) -> Option<AccessChange> {
        match (user, passwords) {
            (ADMINISTRATOR, _) => None,
            (_, []) => self.entries.contains_key(user.as_bytes()).then(|| AccessChange::Delete { user: user.to_owned() }),
            _ => self.replacement(user, passwords, scoped(user, &self.discovery)),
        }
    }

    #[must_use]
    pub fn plan_administrator(&self, passwords: &NEVec<&SecretString>) -> Option<AccessChange> {
        self.replacement(ADMINISTRATOR, passwords.iter().copied(), [Rule::Pattern("*".to_owned()), Rule::Channel("*".to_owned()), Rule::AddCategory("all".to_owned())])
    }

    fn replacement<'secret>(&self, user: &str, passwords: impl IntoIterator<Item: Borrow<&'secret SecretString>>, grants: impl IntoIterator<Item = Rule>) -> Option<AccessChange> {
        let secrets = passwords.into_iter().map(|password| Rule::AddHashedPass(password_hash(password.borrow())));
        let rules = iter::chain([Rule::On], secrets).chain(grants).collect::<Vec<_>>();
        let words = self.entries.get(user.as_bytes()).into_iter().flat_map(|words| words.split(|&byte| byte == b' ').enumerate());
        let held = words.filter_map(|(index, word)| (index != 1 || word != b"sanitize-payload").then_some(word));
        held.ne(rules.iter().flat_map(ToRedisArgs::to_redis_args)).then(|| AccessChange::Set { user: user.to_owned(), rules })
    }
}

fn scoped(user: &str, discovery: &[&str]) -> Vec<Rule> {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    let pattern = escaped.chain([':', '*']).collect::<String>();
    let scope = [Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern), Rule::RemoveCategory("all".to_owned())];
    let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
    let global = ["scan", "randomkey", "dbsize", "pubsub", "client|tracking", "function", "script"].map(|command| Rule::RemoveCommand(command.to_owned()));
    let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
    let indexed = discovery.iter().map(|&command| Rule::RemoveCommand(command.to_owned()));
    scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).chain(indexed).collect()
}

// --- [EXECUTION]

impl Server {
    pub async fn observe(&self) -> Result<Users, ValkeyError> {
        let mut requests = redis::pipe();
        requests.add_command(Cmd::acl_list()).cmd("COMMAND").arg(("LIST", "FILTERBY", "PATTERN", "ts.*"));
        let (users, commands) = requests
            .ignore_errors()
            .query_async::<(RedisResult<Vec<Vec<u8>>>, RedisResult<Vec<String>>)>(&mut self.0.clone())
            .await
            .map_err(command_error(ADMINISTRATOR, "ACL LIST / COMMAND LIST"))?;
        Ok(Users::new(users.map_err(command_error(ADMINISTRATOR, "ACL LIST"))?, &commands.map_err(command_error(ADMINISTRATOR, "COMMAND LIST"))?))
    }

    pub async fn apply(&self, changes: &[AccessChange]) -> Result<(), NEVec<ValkeyError>> {
        let mut batch = redis::pipe();
        batch.atomic().ignore_errors();
        for change in changes {
            match change {
                AccessChange::Set { user, rules } => batch.acl_setuser(user).arg(Rule::Reset).arg(rules),
                AccessChange::Delete { user } => batch.acl_deluser(&[user]),
            };
        }
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(|source| NEVec::new(command_error(ADMINISTRATOR, "EXEC")(source)))?;
        let sent = changes.iter().map(|change| match change {
            AccessChange::Set { user, .. } => (user.as_str(), "ACL SETUSER"),
            AccessChange::Delete { user } => (user.as_str(), "ACL DELUSER"),
        });
        let failures = iter::zip(sent.chain([(ADMINISTRATOR, "ACL SAVE")]), replies).filter_map(|((user, command), reply)| reply.err().map(command_error(user, command)));
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }
}

pub(crate) fn password_hash(password: &SecretString) -> String { hex::encode(hmac_sha256::Hash::hash(password.expose_secret().as_bytes())) }
