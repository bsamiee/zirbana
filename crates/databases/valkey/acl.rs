use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use redis::{Cmd, FromRedisValue, ParsingError, RedisError, Value};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use crate::errors::{Subject, ValkeyError};
use crate::key_prefix;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "default";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope<'name> {
    Server,
    Namespace { name: &'name str, access: Access },
}

#[derive(Debug, Clone)]
pub struct Grant<'name> {
    pub scope: Scope<'name>,
    pub passwords: NEVec<&'name SecretString>,
}

#[derive(Debug, Clone, Default)]
pub struct Changes<'name> {
    pub users: BTreeMap<&'name str, Option<Grant<'name>>> = BTreeMap::new(),
    pub retired_namespaces: BTreeSet<&'name str> = BTreeSet::new(),
    pub erased_namespaces: BTreeSet<&'name str> = BTreeSet::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum LoginState {
    Absent,
    Altered,
    Granted,
}

// --- [REQUESTS]

pub(crate) struct Request<'user> {
    pub(crate) command: &'static str,
    pub(crate) user: Option<&'user [u8]> = None,
    pub(crate) rules: Option<String> = None,
}

impl Request<'_> {
    pub(crate) fn encode(&self) -> Cmd {
        let rules = self.rules.as_ref().map(|rules| rules.split_ascii_whitespace().collect::<Vec<_>>());
        Cmd::new().arg(self.command.split(' ').collect::<Vec<_>>()).arg(self.user).arg(rules).take()
    }

    pub(crate) fn refused(&self, source: RedisError) -> ValkeyError {
        let user = self.user.map(|name| Subject::User(str::from_utf8(name).map_or_else(|_| name.escape_ascii().to_string(), str::to_owned)));
        ValkeyError::Command { command: self.command, subject: user, source }
    }
}

// --- [LISTINGS]

pub(crate) struct Listing {
    pub(crate) overrides: CommandOverrides,
    pub(crate) entries: Vec<Vec<u8>>,
}

impl Listing {
    fn users(&self) -> BTreeMap<&[u8], BTreeSet<&[u8]>> {
        let entries = self.entries.iter().filter_map(|entry| {
            let mut words = entry.strip_prefix(b"user ")?.split(|&byte| byte == b' ');
            Some((words.next()?, words.filter(|&word| word != b"sanitize-payload").collect()))
        });
        entries.collect()
    }

    pub(crate) fn states<'name>(&self, grants: &BTreeMap<&'name str, Grant<'_>>) -> BTreeMap<&'name str, LoginState> {
        let current = self.users();
        let states = grants.iter().map(|(&name, grant)| match current.get(name.as_bytes()) {
            None => (name, LoginState::Absent),
            Some(user) if *user == words(&self.overrides.rules(Some(grant))) => (name, LoginState::Granted),
            Some(_) => (name, LoginState::Altered),
        });
        states.collect()
    }

    pub(crate) fn requests<'users>(&'users self, changes: &'users Changes<'_>) -> Vec<Request<'users>> {
        let current = self.users();
        let retired = current.iter().filter(|(_, user)| changes.retired_namespaces.iter().any(|namespace| reaches_only(user, namespace))).map(|(&name, _)| (name, None));
        let named = changes.users.iter().map(|(name, grant)| (name.as_bytes(), (grant.is_some() || *name == ADMINISTRATOR).then(|| self.overrides.rules(grant.as_ref()))));
        let requests = retired.chain(named).collect::<BTreeMap<_, _>>().into_iter().flat_map(|(name, rules)| {
            let has_excess = rules.as_deref().zip(current.get(name)).is_some_and(|(rules, user)| !user.is_subset(&words(rules)));
            let change = Request { command: rules.as_ref().map_or("ACL DELUSER", |_| "ACL SETUSER"), user: Some(name), rules };
            iter::once(change).chain(has_excess.then_some(Request { command: "CLIENT KILL USER", user: Some(name), .. }))
        });
        requests.collect()
    }
}

// --- [RULES]

#[derive(Default)]
pub(crate) struct CommandOverrides(BTreeMap<String, Access>);

impl CommandOverrides {
    pub(crate) fn rules(&self, grant: Option<&Grant<'_>>) -> String {
        let Some(Grant { scope, passwords }) = grant else { return "reset".to_owned() };
        let permissions = match *scope {
            Scope::Server => "~* &* +@all".to_owned(),
            Scope::Namespace { name, access } => {
                let keys = pattern(name);
                let (channels, categories) = match access {
                    Access::Read => (String::new(), "+@read"),
                    Access::Write => (format!("&{keys}"), "+@read +@write +@hash +@pubsub"),
                };
                let commands = self.0.iter().filter(|(_, needed)| **needed <= access).map(|(rule, _)| rule).join(" ");
                format!("~{keys} resetchannels {channels} -@all {categories} +@connection +@transaction {commands} -@dangerous -pubsub -client|tracking +script|load +script|exists +info +time")
            }
        };
        let hashes = passwords.iter().map(|password| format!("#{}", hex::encode(Sha256::digest(password.expose_secret().as_bytes())))).join(" ");
        format!("reset on {hashes} {permissions}")
    }
}

impl FromRedisValue for CommandOverrides {
    fn from_redis_value(commands: Value) -> Result<Self, ParsingError> {
        let commands = Vec::<(String, Value, Vec<String>, Value, Value, Value, Vec<String>, Value, Vec<BTreeMap<String, Value>>, Self)>::from_redis_value(commands)?;
        let is_key = |flags: &[Value]| !flags.iter().any(|flag| matches!(flag, Value::SimpleString(label) if label == "not_key"));
        let overrides = commands.into_iter().flat_map(|(name, _, flags, _, _, _, categories, _, keys, Self(subcommands))| {
            let is_granted = categories.iter().any(|category| matches!(category.as_str(), "@read" | "@write"));
            let has_keys = keys.iter().any(|spec| spec.get("flags").and_then(Value::as_sequence).is_some_and(is_key));
            let rule = match (is_granted, has_keys) {
                (false, true) => Some(("+", if flags.iter().any(|flag| flag == "readonly") { Access::Read } else { Access::Write })),
                (true, false) => Some(("-", Access::Read)),
                (true, true) | (false, false) => None,
            };
            subcommands.into_iter().chain(rule.map(|(sign, needed)| (format!("{sign}{}", name.to_ascii_lowercase()), needed)))
        });
        Ok(Self(overrides.collect()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn pattern(namespace: &str) -> String { format!("{}*", key_prefix(namespace)) }

fn words(rules: &str) -> BTreeSet<&[u8]> { rules.split_ascii_whitespace().filter(|&word| word != "reset").map(str::as_bytes).collect() }

fn reaches_only(user: &BTreeSet<&[u8]>, namespace: &str) -> bool {
    let [keys, channels] = ['~', '&'].map(|kind| format!("{kind}{}", pattern(namespace)));
    let mut reach = user.iter().filter(|&&word| matches!(word, [b'~' | b'&' | b'%' | b'(', ..] | [b'r', b'o', b'l', b'e', b'=', ..]));
    user.contains(keys.as_bytes()) && reach.all(|&word| word == keys.as_bytes() || word == channels.as_bytes())
}
