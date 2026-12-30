use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use redis::{Cmd, FromRedisValue, ParsingError, Value, cmd};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use crate::errors::Subject;
use crate::key_prefix;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "default";

pub(crate) const DISABLED: &str = "reset";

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
    pub scope: Scope<'name>,
    pub passwords: NEVec<&'name SecretString>,
}

impl Grant<'_> {
    pub(crate) fn rules(&self, CommandOverrides(overrides): &CommandOverrides) -> String {
        let commands = |signs: &[char]| overrides.iter().filter(|rule| rule.starts_with(signs)).join(" ");
        let permissions = match self.scope {
            Scope::Server => "~* &* +@all".to_owned(),
            Scope::Namespace { name, access: Access::Read } =>
                format!("~{} resetchannels -@all +@read +@connection +@transaction {} -@dangerous -client|tracking +info +time", pattern(name), commands(&['-'])),
            Scope::Namespace { name, access: Access::Write } => {
                let (pattern, categories) = (pattern(name), "-@all +@read +@write +@hash +@connection +@transaction +@pubsub");
                format!("~{pattern} resetchannels &{pattern} {categories} {} -@dangerous -pubsub -client|tracking +script|load +script|exists +info +time", commands(&['+', '-']))
            }
        };
        let hashes = self.passwords.iter().map(|password| format!("#{}", hex::encode(Sha256::digest(password.expose_secret().as_bytes())))).join(" ");
        format!("{DISABLED} on {hashes} {permissions}")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Changes<'name> {
    pub users: BTreeMap<&'name str, Option<Grant<'name>>> = BTreeMap::new(),
    pub retired_namespaces: BTreeSet<&'name str> = BTreeSet::new(),
    pub erased_namespaces: BTreeSet<&'name str> = BTreeSet::new(),
}

// --- [USERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum LoginState {
    Absent,
    Altered,
    Granted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Right<'rule> {
    Password(&'rule [u8]),
    Unsanitized,
    Command(&'rule [u8]),
    Keys(&'rule [u8]),
    Channels(&'rule [u8]),
    Other(&'rule [u8]),
}

impl<'rule> Right<'rule> {
    fn read(rule: &'rule [u8]) -> Option<Self> {
        match rule {
            b"nopass" | [b'#', ..] => Some(Self::Password(rule)),
            b"skip-sanitize-payload" => Some(Self::Unsanitized),
            [b'+', command @ ..] => Some(Self::Command(command)),
            [b'~', pattern @ ..] => Some(Self::Keys(pattern)),
            [b'&', pattern @ ..] => Some(Self::Channels(pattern)),
            [b'%' | b'(', ..] | [b'r', b'o', b'l', b'e', b'=', ..] => Some(Self::Other(rule)),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct User<'rule> {
    is_enabled: bool,
    rights: BTreeSet<Right<'rule>>,
    restrictions: BTreeSet<&'rule [u8]>,
}

impl<'rule> User<'rule> {
    fn new(rules: impl Iterator<Item = &'rule [u8]> + Clone) -> Self {
        let restrictions = rules.clone().filter(|&rule| matches!(rule, b"resetdbs" | [b'-', ..] | [b'd', b'b', b'=', ..]));
        Self { is_enabled: rules.clone().any(|rule| rule == b"on"), rights: rules.filter_map(Right::read).collect(), restrictions: restrictions.collect() }
    }

    fn granted(rules: &'rule str) -> Self { Self::new(rules.split_ascii_whitespace().map(str::as_bytes)) }

    fn only_pattern(&self) -> Option<&'rule [u8]> {
        let reach = self.rights.iter().filter(|right| !matches!(right, Right::Password(_) | Right::Unsanitized | Right::Command(_))).collect::<Vec<_>>();
        match reach.as_slice() {
            [Right::Keys(keys)] => Some(*keys),
            [Right::Keys(keys), Right::Channels(channels)] if keys == channels => Some(*keys),
            _ => None,
        }
    }

    fn exceeds(&self, desired: &User<'_>) -> bool { !self.rights.is_subset(&desired.rights) }
}

// --- [LISTINGS]

pub(crate) struct Listing {
    pub(crate) overrides: CommandOverrides,
    pub(crate) entries: Vec<Vec<u8>>,
}

impl Listing {
    fn users(&self) -> BTreeMap<&[u8], User<'_>> {
        let entries = self.entries.iter().filter_map(|entry| {
            let mut words = entry.strip_prefix(b"user ")?.split(|&byte| byte == b' ');
            Some((words.next()?, User::new(words)))
        });
        entries.collect()
    }

    pub(crate) fn states<'name>(&self, grants: &BTreeMap<&'name str, Grant<'_>>) -> BTreeMap<&'name str, LoginState> {
        let current = self.users();
        let states = grants.iter().map(|(&name, grant)| {
            let state = match current.get(name.as_bytes()) {
                None => LoginState::Absent,
                Some(user) if *user == User::granted(&grant.rules(&self.overrides)) => LoginState::Granted,
                Some(_) => LoginState::Altered,
            };
            (name, state)
        });
        states.collect()
    }

    pub(crate) fn requests(&self, changes: &Changes<'_>) -> Vec<((&'static str, Option<Subject>), Cmd)> {
        let current = self.users();
        let retired_patterns = changes.retired_namespaces.iter().map(|namespace| pattern(namespace).into_bytes()).collect::<BTreeSet<_>>();
        let is_unnamed = |name: &[u8]| !str::from_utf8(name).is_ok_and(|name| changes.users.contains_key(name));
        let retired = current.iter().filter(|(name, user)| is_unnamed(name) && user.only_pattern().is_some_and(|pattern| retired_patterns.contains(pattern))).map(|(&name, _)| (name, None));
        let named = changes.users.iter().map(|(name, grant)| match grant {
            Some(grant) => (name.as_bytes(), Some(grant.rules(&self.overrides))),
            None => (name.as_bytes(), (*name == ADMINISTRATOR).then(|| DISABLED.to_owned())),
        });
        let requests = retired.chain(named).flat_map(|(name, rules)| {
            let subject = Some(Subject::User(str::from_utf8(name).map_or_else(|_| name.escape_ascii().to_string(), str::to_owned)));
            let is_narrower = rules.as_ref().zip(current.get(name)).is_some_and(|(rules, user)| user.exceeds(&User::granted(rules)));
            let change = match rules {
                None => ("ACL DELUSER", Cmd::acl_deluser(&[name])),
                Some(rules) => ("ACL SETUSER", Cmd::acl_setuser(name).arg(rules.split_ascii_whitespace().collect::<Vec<_>>()).take()),
            };
            let ending = is_narrower.then(|| ("CLIENT KILL USER", cmd("CLIENT").arg(("KILL", "USER", name)).take()));
            [Some(change), ending].into_iter().flatten().map(move |(command, request)| ((command, subject.clone()), request))
        });
        requests.collect()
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
