use core::marker::PhantomData;
use core::num::NonZero;
use core::str::FromStr;

use http::uri::PathAndQuery;
use nonempty_collections::NEVec;
use nutype::nutype;
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs, DeserializeFromStr, serde_as};

use crate::{Duration, ExternallyTagged, Object, Refusal, Rule, Tagged, Word};

// --- [TYPES] ---------------------------------------------------------------------------

pub type Command = NEVec<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "When a kept thing starts.")]
#[serde(rename_all = "lowercase")]
pub enum Start {
    #[schemars(description = "With its computer.")]
    Boot,
    #[schemars(description = "With its user's login.")]
    Login,
    #[schemars(description = "At a stated act alone.")]
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Whether a kept thing starts again after it exits.")]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Restart {
    #[schemars(description = "Not after any exit.")]
    Never,
    #[schemars(description = "After it exits with a failure.")]
    OnFailure,
    #[schemars(description = "After any exit.")]
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(description = "A signal that asks a program to stop, by its name without `SIG`.")]
#[serde(rename_all = "UPPERCASE")]
#[display(rename_all = "UPPERCASE")]
pub enum Signal {
    Hup,
    Int,
    Quit,
    Kill,
    Usr1,
    Usr2,
    Term,
    Winch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(description = "What renews an expiring container's time.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Renew {
    #[schemars(description = "An act through the engine, or traffic of the container.")]
    Activity,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How many starts a supervisor tries: a count, or no limit.")]
#[serde(rename_all = "lowercase")]
pub enum Attempts {
    #[schemars(description = "No limit.")]
    Unlimited,
    #[serde(untagged)]
    Count(NonZero<u32>),
}

#[nutype(validate(with = routed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct HttpPath(String);

fn routed(path: &str) -> Result<(), Refusal> {
    let whole = || PathAndQuery::from_str(path).is_ok_and(|target| target.as_str() == path);
    (path.starts_with('/') && !path.chars().any(|character| character.is_whitespace() || character.is_control()) && whole()).ok_or_else(|| Refusal::Value { rule: Rule::Path, found: path.to_owned() })
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(description = "Where an HTTP probe asks, written as a path with an optional port before it: `'/health'`, `':9100/metrics'`.")]
#[schemars(with = "String")]
pub struct Http {
    pub port: Option<NonZero<u16>>,
    pub path: HttpPath,
}

impl FromStr for Http {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || Refusal::Value { rule: Rule::Http, found: s.to_owned() };
        let (head, path) = s.split_at(s.find('/').unwrap_or(s.len()));
        let port = match head.strip_prefix(':') {
            None if head.is_empty() => None,
            Some(digits)
                if digits.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(port) = digits.parse() =>
                Some(port),
            None | Some(_) => return Err(refused()),
        };
        match HttpPath::try_new(path) {
            Ok(path) => Ok(Self { port, path }),
            Err(_) => Err(refused()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(description = "Ready once an HTTP request answers.")]
#[schemars(deny_unknown_fields)]
pub struct HttpProbe {
    #[schemars(description = "Where the request goes.")]
    pub http: Http,
    #[schemars(description = "How long a start may take to answer: 60 seconds unless stated.")]
    #[schemars(default = "Ready::within")]
    pub within: Duration = Ready::within(),
}

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(description = "Ready once a port accepts a connection.")]
#[schemars(deny_unknown_fields)]
pub struct TcpProbe {
    #[schemars(description = "Port that accepts.")]
    pub tcp: NonZero<u16>,
    #[schemars(description = "How long a start may take to accept: 60 seconds unless stated.")]
    #[schemars(default = "Ready::within")]
    pub within: Duration = Ready::within(),
}

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(description = "Ready once a command exits with success.")]
#[schemars(deny_unknown_fields)]
pub struct ExecProbe {
    #[schemars(description = "Command that succeeds.")]
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub exec: Command,
    #[schemars(description = "How long a start may take to succeed: 60 seconds unless stated.")]
    #[schemars(default = "Ready::within")]
    pub within: Duration = Ready::within(),
}

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(description = "When a started thing counts as ready: on the word of systemd's notify protocol, or once a probe answers.")]
#[schemars(rename_all = "lowercase")]
pub enum Ready {
    #[schemars(description = "The program tells systemd itself.")]
    Notify,
    #[schemars(untagged)]
    Http(HttpProbe),
    #[schemars(untagged)]
    Tcp(TcpProbe),
    #[schemars(untagged)]
    Exec(ExecProbe),
}

impl Ready {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Probe {
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    http: Option<Http>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    tcp: Option<NonZero<u16>>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    exec: Option<Command>,
    within: Duration = Ready::within(),
}

impl<'de> Tagged<'de> for Ready {
    const EXPECTED: &'static str = "`notify`, or one probe of `http`, `tcp`, or `exec` beside an optional `within`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        (word == "notify").then_some(Self::Notify).ok_or_else(|| E::invalid_value(Unexpected::Str(word), &Self::EXPECTED))
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match Probe::deserialize(MapAccessDeserializer::new(map))? {
            Probe { http: Some(http), tcp: None, exec: None, within } => Ok(Self::Http(HttpProbe { http, within })),
            Probe { http: None, tcp: Some(tcp), exec: None, within } => Ok(Self::Tcp(TcpProbe { tcp, within })),
            Probe { http: None, tcp: None, exec: Some(exec), within } => Ok(Self::Exec(ExecProbe { exec, within })),
            Probe { http: _, tcp: _, exec: _, within: _ } => Err(A::Error::invalid_value(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How a kept thing is stopped.")]
#[serde(default, deny_unknown_fields)]
pub struct Stop {
    #[schemars(description = "Signal sent first, where its supervisor sends `TERM` or the image's own if none is stated.")]
    #[serde_as(deserialize_as = "Option<Word<Signal>>")]
    pub signal: Option<Signal> = None,
    #[schemars(description = "How long it may take to exit before it is killed: 10 seconds unless stated.")]
    pub within: Duration = Self::within(),
}

impl Stop {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(10).unwrap() }) }
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How a daemon or a container is kept: when it starts and starts again, how many starts its supervisor tries, when it counts \
    as ready, and how it stops.")]
#[serde(default, deny_unknown_fields, bound(deserialize = "S: Default, R: Default, Option<Word<Start>>: DeserializeAs<'de, S>, Option<Word<Restart>>: DeserializeAs<'de, R>"))]
#[schemars(rename = "Keep", bound = "S: JsonSchema + Default, R: JsonSchema + Default")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Keep<S = Option<Start>, R = Option<Restart>> {
    #[schemars(description = "When it starts: at login under user scope and at boot under system scope for a daemon, at boot for a stable or \
        expiring container, and at a stated act alone for an ephemeral one, unless stated.")]
    #[serde_as(deserialize_as = "Option<Word<Start>>")]
    pub start: S,
    #[schemars(description = "Whether it starts again after it exits: on failure for a daemon, always for a stable or expiring container, and \
        never for an ephemeral one, unless stated.")]
    #[serde_as(deserialize_as = "Option<Word<Restart>>")]
    pub restart: R,
    #[schemars(description = "How many starts its supervisor tries: no limit unless stated.")]
    #[serde_as(deserialize_as = "Word<Attempts>")]
    pub attempts: Attempts = Attempts::Unlimited,
    #[schemars(description = "When a started thing counts as ready, where none makes it ready once started.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Ready>>")]
    pub ready: Option<Ready> = None,
    #[schemars(description = "How it is stopped.")]
    #[serde_as(deserialize_as = "Object<Stop>")]
    pub stop: Stop = Stop { .. },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsonSchema, derive_more::Display)]
#[schemars(description = "When a container stops existing.")]
#[schemars(rename_all = "lowercase", deny_unknown_fields)]
#[display(rename_all = "lowercase")]
pub enum Lifetime {
    #[schemars(description = "Removed when it stops, or when its session's last connection closes.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ephemeral", "module": "zirbana", "positional": [] } }))]
    Ephemeral,
    #[schemars(description = "Removed once a time passes, which a stated condition renews.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "expiring", "module": "zirbana", "positional": ["time"] } }))]
    #[display("{}", Self::EXPIRING)]
    Expiring {
        #[schemars(description = "Time until it is removed.")]
        time: Duration,
        #[schemars(description = "What renews that time.")]
        renew: Option<Renew>,
    },
    #[schemars(description = "Removed by a stated act of a person alone.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "stable", "module": "zirbana", "positional": [] } }))]
    #[default]
    Stable,
}

impl Lifetime {
    pub const EXPIRING: &'static str = "expiring";
}

#[serde_as]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expiring {
    time: Duration,
    #[serde_as(deserialize_as = "Option<Word<Renew>>")]
    renew: Option<Renew>,
}

impl<'de> Tagged<'de> for Lifetime {
    const EXPECTED: &'static str = "`ephemeral`, `stable`, or one key `expiring` holding its fields";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match word {
            "ephemeral" => Ok(Self::Ephemeral),
            "stable" => Ok(Self::Stable),
            _ => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
        }
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match map.next_key::<String>()? {
            Some(form) if form == Self::EXPIRING => map.next_value_seed(Object(PhantomData)).map(|Expiring { time, renew }| Self::Expiring { time, renew }),
            Some(form) => Err(A::Error::invalid_value(Unexpected::Str(&form), &Self::EXPECTED)),
            None => Err(A::Error::invalid_length(0, &Self::EXPECTED)),
        }
    }
}

impl<'de> Deserialize<'de> for Lifetime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        ExternallyTagged::<Self>::deserialize_as(deserializer)
    }
}
