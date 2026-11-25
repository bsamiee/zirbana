//! How a continuously running thing is kept, and when a container stops existing: `keep` and `lifetime`, as a writer states them.
//!
//! A field left out takes its type's default, and `start` and `restart` stay absent, since their defaults depend on what is kept, which the resolver
//! knows.

use core::marker::PhantomData;
use core::num::NonZero;
use core::str::FromStr;

use http::uri::PathAndQuery;
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use nutype::nutype;
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs, DeserializeFromStr, serde_as};

use crate::{Duration, ExternallyTagged, Object, Refusal, Rule, Tagged, Word};

/// A program and its arguments, as an argument list.
pub type Command = NEVec<String>;

/// How a daemon, a container, or an app process is kept.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields, bound(deserialize = "S: Default, R: Default, Option<Word<Start>>: DeserializeAs<'de, S>, Option<Word<Restart>>: DeserializeAs<'de, R>"))]
#[schemars(rename = "Keep", bound = "S: JsonSchema + Default, R: JsonSchema + Default")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, and the tests of decode construct every one")]
// `S` and `R` are its `start` and `restart` as a stage holds them: as stated, or as the resolver decides them by what is kept (decision 386).
pub struct Keep<S = Option<Start>, R = Option<Restart>> {
    /// When it starts.
    #[serde_as(deserialize_as = "Option<Word<Start>>")]
    pub start: S,
    /// Whether it starts again after it exits.
    #[serde_as(deserialize_as = "Option<Word<Restart>>")]
    pub restart: R,
    /// How many starts its supervisor tries.
    #[serde_as(deserialize_as = "Word<Attempts>")]
    pub attempts: Attempts = Attempts::Unlimited,
    /// When a started thing counts as ready, where none makes it ready once started.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Ready>>")]
    pub ready: Option<Ready> = None,
    /// How it is stopped.
    #[serde_as(deserialize_as = "Object<Stop>")]
    pub stop: Stop = Stop { .. },
}

/// When a kept thing starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Start {
    /// With its computer.
    Boot,
    /// With its user's login.
    Login,
    /// At a stated act alone.
    Manual,
}

/// Whether a kept thing starts again after it exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Restart {
    /// Not after any exit.
    Never,
    /// After it exits with a failure.
    OnFailure,
    /// After any exit.
    Always,
}

/// How many starts a supervisor tries: a count, or no limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Attempts {
    /// No limit.
    #[default]
    Unlimited,
    #[serde(untagged)]
    Count(NonZero<u32>),
}

/// When a started thing counts as ready: on the word of systemd's notify protocol, or once a probe answers.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum Ready {
    /// The program tells systemd itself.
    Notify,
    #[schemars(untagged)]
    Http(HttpProbe),
    #[schemars(untagged)]
    Tcp(TcpProbe),
    #[schemars(untagged)]
    Exec(ExecProbe),
}

/// Fields of a probe as a writer states them, one of `http`, `tcp`, and `exec` beside an optional `within`, a probe key that holds null refused at
/// its path.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Probe {
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    http: Option<Http>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    tcp: Option<NonZero<u16>>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    exec: Option<Command>,
    within: Duration = waited(),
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

/// Ready once an HTTP request answers.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct HttpProbe {
    /// Where the request goes.
    pub http: Http,
    /// How long a start may take to answer: 60 seconds unless stated.
    #[schemars(default = "waited")]
    pub within: Duration = waited(),
}

/// Ready once a port accepts a connection.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct TcpProbe {
    /// Port that accepts.
    pub tcp: NonZero<u16>,
    /// How long a start may take to accept: 60 seconds unless stated.
    #[schemars(default = "waited")]
    pub within: Duration = waited(),
}

/// Ready once a command exits with success.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ExecProbe {
    /// Command that succeeds.
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub exec: Command,
    /// How long a start may take to succeed: 60 seconds unless stated.
    #[schemars(default = "waited")]
    pub within: Duration = waited(),
}

const fn waited() -> Duration { Duration(SignedDuration::from_secs(60)) }

/// Where an HTTP probe asks, written as a path with an optional port before it: `'/health'`, `':9100/metrics'`.
#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String")]
pub struct Http {
    /// Port the request goes to, where the probe states one.
    pub port: Option<NonZero<u16>>,
    /// Path of the request.
    pub path: HttpPath,
}

impl FromStr for Http {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || Refusal::Value { rule: Rule::Http, found: s.to_owned() };
        let (port, path) = match s.strip_prefix(':').map(|rest| rest.split_at(rest.find('/').unwrap_or(rest.len()))) {
            None => (None, s),
            // `u16` reads a leading `+` as a sign, which no port holds.
            Some((digits, path))
                if digits.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(port) = digits.parse() =>
                (Some(port), path),
            Some(_) => return Err(refused()),
        };
        // The path's own refusal names the path alone, where the probe's names all it states.
        match HttpPath::try_new(path) {
            Ok(path) => Ok(Self { port, path }),
            Err(_) => Err(refused()),
        }
    }
}

/// Path of an HTTP request: `/`, then no whitespace and no control character, and a request target `http` reads whole, with no fragment.
#[nutype(validate(with = routed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct HttpPath(String);

/// `http` refuses each byte a request line cannot hold and drops a fragment, so the target it reads is the path whole or none.
fn routed(path: &str) -> Result<(), Refusal> {
    let whole = || PathAndQuery::from_str(path).is_ok_and(|target| target.as_str() == path);
    (path.starts_with('/') && !path.chars().any(|character| character.is_whitespace() || character.is_control()) && whole()).ok_or_else(|| Refusal::Value { rule: Rule::Path, found: path.to_owned() })
}

/// How a kept thing is stopped.
#[serde_as]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Stop {
    /// Signal sent first, where its supervisor sends `TERM` or the image's own if none is stated.
    #[serde_as(deserialize_as = "Option<Word<Signal>>")]
    pub signal: Option<Signal> = None,
    /// How long it may take to exit before it is killed: 10 seconds unless stated.
    pub within: Duration = Duration(SignedDuration::from_secs(10)),
}

/// A signal that asks a program to stop, by its name without `SIG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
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

/// When a container stops existing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsonSchema, derive_more::Display)]
#[schemars(rename_all = "lowercase", deny_unknown_fields)]
#[display(rename_all = "lowercase")]
pub enum Lifetime {
    /// Removed when it stops, or when its session's last connection closes.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ephemeral", "module": "zirbana", "positional": [] } }))]
    Ephemeral,
    /// Removed once a time passes, which a stated condition renews.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "expiring", "module": "zirbana", "positional": ["time"] } }))]
    #[display("{}", Self::EXPIRING)]
    Expiring {
        /// Time until it is removed.
        time: Duration,
        /// What renews that time.
        renew: Option<Renew>,
    },
    /// Removed by a stated act of a person alone.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "stable", "module": "zirbana", "positional": [] } }))]
    #[default]
    Stable,
}

impl Lifetime {
    /// The word of the expiring form: its key in a document, and the value of a container's `zirbana.lifetime` label a sweep reads (decision 212).
    pub const EXPIRING: &'static str = "expiring";
}

/// Fields of the `expiring` form of a lifetime.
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

/// A lifetime decodes by its forms wherever a field holds one.
impl<'de> Deserialize<'de> for Lifetime {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        ExternallyTagged::<Self>::deserialize_as(deserializer)
    }
}

/// What renews an expiring container's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Renew {
    /// An act through the engine, or traffic of the container.
    Activity,
}
