use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use redis::{Cmd, FromRedisValue, ParsingError, Value, cmd};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use crate::key_prefix;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "default";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    pub user: &'name str,
    pub scope: Scope<'name>,
    pub passwords: Vec<&'name SecretString>,
}

#[derive(Debug, Clone, Default)]
pub struct Changes<'name> {
    pub grants: Vec<Grant<'name>> = Vec::new(),
    pub revoked_users: Vec<&'name str> = Vec::new(),
    pub retired_namespaces: Vec<&'name str> = Vec::new(),
    pub erased_namespaces: Vec<&'name str> = Vec::new(),
}

impl Changes<'_> {
    pub(crate) fn requests<'change>(&'change self, overrides: &CommandOverrides, entries: &'change [Vec<u8>]) -> impl Iterator<Item = ((&'static str, Option<&'change [u8]>), Cmd)> + use<'change> {
        let current = entries.iter().filter_map(|entry| User::parse(entry)).map(|user| (user.name, user)).collect::<BTreeMap<_, _>>();
        let retired_patterns = self.retired_namespaces.iter().map(|namespace| pattern(namespace).into_bytes()).collect::<HashSet<_>>();
        let retired = current.values().filter(|user| user.only_pattern().is_some_and(|pattern| retired_patterns.contains(pattern))).map(|user| (user.name, None));
        let revoked = self.revoked_users.iter().map(|&user| (user.as_bytes(), (user == ADMINISTRATOR).then(Rules::disabled)));
        let granted = self.grants.iter().map(|grant| (grant.user.as_bytes(), Some(Rules::new(grant.scope, overrides, &grant.passwords))));
        let desired = retired.chain(revoked).chain(granted).collect::<BTreeMap<_, _>>();
        desired.into_iter().flat_map(move |(name, rules)| {
            let is_narrower = rules.as_ref().zip(current.get(name)).is_some_and(|(rules, user)| user.exceeds(rules));
            let change = match rules {
                None => ("ACL DELUSER", Cmd::acl_deluser(&[name])),
                Some(Rules(words)) => ("ACL SETUSER", Cmd::acl_setuser(name).arg(words).take()),
            };
            let ending = is_narrower.then(|| ("CLIENT KILL USER", cmd("CLIENT").arg(("KILL", "USER", name)).take()));
            iter::once(change).chain(ending).map(move |(command, request)| ((command, Some(name)), request))
        })
    }
}

// --- [USERS]

#[derive(derive_more::Display)]
#[display("{}", _0.join(" "))]
pub(crate) struct Rules(Vec<String>);

impl Rules {
    pub(crate) fn disabled() -> Self { Self(vec!["reset".to_owned()]) }

    pub(crate) fn new(scope: Scope<'_>, CommandOverrides(overrides): &CommandOverrides, passwords: &[&SecretString]) -> Self {
        let commands = |signs: &[char]| overrides.iter().filter(|rule| rule.starts_with(signs)).map(String::as_str).collect::<Vec<_>>().join(" ");
        let permissions = match scope {
            Scope::Server => "on ~* &* +@all".to_owned(),
            Scope::Namespace { name, access: Access::Read } =>
                format!("on ~{} resetchannels -@all +@read +@connection +@transaction {} -@dangerous -client|tracking +info +time", pattern(name), commands(&['-'])),
            Scope::Namespace { name, access: Access::Write } => {
                let (pattern, categories) = (pattern(name), "-@all +@read +@write +@hash +@connection +@transaction +@pubsub");
                format!("on ~{pattern} resetchannels &{pattern} {categories} {} -@dangerous -pubsub -client|tracking +script|load +script|exists +info +time", commands(&['+', '-']))
            }
        };
        let hashes = passwords.iter().map(|password| format!("#{}", hex::encode(Sha256::digest(password.expose_secret().as_bytes()))));
        let Self(reset) = Self::disabled();
        Self(reset.into_iter().chain(hashes).chain(permissions.split_ascii_whitespace().map(str::to_owned)).collect())
    }
}

struct User<'entry> {
    name: &'entry [u8],
    rules: Vec<&'entry [u8]>,
}

impl<'entry> User<'entry> {
    fn parse(entry: &'entry [u8]) -> Option<Self> {
        let mut words = entry.strip_prefix(b"user ")?.split(|&byte| byte == b' ');
        Some(Self { name: words.next()?, rules: words.collect() })
    }

    fn only_pattern(&self) -> Option<&'entry [u8]> {
        let mut patterns = self.rules.iter().copied().filter(|rule| is_reach(rule));
        match (patterns.next()?, patterns.next(), patterns.next()) {
            ([b'~', keys @ ..], None, _) => Some(keys),
            ([b'~', keys @ ..], Some([b'&', channels @ ..]), None) if keys == channels => Some(keys),
            _ => None,
        }
    }

    fn exceeds(&self, Rules(words): &Rules) -> bool {
        let mut grants = self.rules.iter().copied().filter(|rule| matches!(*rule, b"nopass" | [b'#' | b'+', ..]) || is_reach(rule));
        grants.any(|grant| !words.iter().any(|word| word.as_bytes() == grant))
    }
}

// --- [COMMANDS]

#[derive(Default)]
pub(crate) struct CommandOverrides(BTreeSet<String>);

impl FromRedisValue for CommandOverrides {
    fn from_redis_value(commands: Value) -> Result<Self, ParsingError> {
        let commands = Vec::<(String, Value, Value, Value, Value, Value, Vec<String>, Value, Vec<BTreeMap<String, Value>>, Self)>::from_redis_value(commands)?;
        let is_key = |flags: &[Value]| !flags.iter().any(|flag| matches!(flag, Value::SimpleString(label) if label == "not_key"));
        let overrides = commands.into_iter().flat_map(|(name, .., categories, _, keys, Self(subcommands))| {
            let is_granted = categories.iter().any(|category| matches!(category.as_str(), "@read" | "@write"));
            let has_keys = keys.iter().any(|spec| spec.get("flags").and_then(Value::as_sequence).is_some_and(is_key));
            let sign = match (is_granted, has_keys) {
                (false, true) => Some('+'),
                (true, false) => Some('-'),
                (true, true) | (false, false) => None,
            };
            subcommands.into_iter().chain(sign.map(|sign| format!("{sign}{}", name.to_ascii_lowercase())))
        });
        Ok(Self(overrides.collect()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn pattern(namespace: &str) -> String { format!("{}*", key_prefix(namespace)) }

fn is_reach(rule: &[u8]) -> bool { matches!(rule, [b'~' | b'&' | b'%' | b'(', ..]) || rule.starts_with(b"role=") }
