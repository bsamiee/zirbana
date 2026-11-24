//! How a continuously running thing is kept, and when a container stops existing: `keep` and `lifetime`, as a writer states them.
//!
//! A field the writer left out stays absent: its default depends on what is kept and where, which the resolver knows.

use core::num::NonZero;
use core::str::FromStr;

use nonempty_collections::NEVec;
use nutype::nutype;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, MapAccess, Unexpected};
use serde_with::{DeserializeFromStr, serde_as};

use crate::{Duration, Formed, Forms, Refusal, Rule};

/// A program and its arguments, as an argument list.
pub type Command = NEVec<String>;

/// How a daemon, a container, or an app process is kept.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Keep {
    /// When it starts.
    pub start: Option<Start>,
    /// Whether it starts again after it exits.
    pub restart: Option<Restart>,
    /// How many starts its supervisor tries.
    pub attempts: Option<Attempts>,
    /// When a started thing counts as ready.
    #[serde_as(deserialize_as = "Option<Formed<Ready>>")]
    #[serde(default)]
    pub ready: Option<Ready>,
    /// How it is stopped.
    pub stop: Option<Stop>,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Attempts {
    /// No limit.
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

/// Fields of a probe as a writer states them, one of `http`, `tcp`, and `exec` beside an optional `within`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    http: Option<Http>,
    tcp: Option<NonZero<u16>>,
    exec: Option<Command>,
    within: Option<Duration>,
}

impl<'de> Forms<'de> for Ready {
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
    /// How long a start may take to answer.
    pub within: Option<Duration>,
}

/// Ready once a port accepts a connection.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct TcpProbe {
    /// Port that accepts.
    pub tcp: NonZero<u16>,
    /// How long a start may take to accept.
    pub within: Option<Duration>,
}

/// Ready once a command exits with success.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ExecProbe {
    /// Command that succeeds.
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub exec: Command,
    /// How long a start may take to succeed.
    pub within: Option<Duration>,
}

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
            Some((digits, path)) => match (digits.bytes().all(|byte| byte.is_ascii_digit()), digits.parse::<NonZero<u16>>()) {
                (true, Ok(port)) => (Some(port), path),
                (false, Ok(_)) | (true | false, Err(_)) => return Err(refused()),
            },
        };
        // The path's own refusal names the path alone, where the probe's names all it states.
        match HttpPath::try_new(path) {
            Ok(path) => Ok(Self { port, path }),
            Err(_) => Err(refused()),
        }
    }
}

/// Path of an HTTP request: `/`, then no whitespace and no control character.
#[nutype(validate(with = routed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, AsRef))]
pub struct HttpPath(String);

fn routed(path: &str) -> Result<(), Refusal> {
    (path.starts_with('/') && !path.chars().any(|character| character.is_whitespace() || character.is_control()))
        .then_some(())
        .ok_or_else(|| Refusal::Value { rule: Rule::Http, found: path.to_owned() })
}

// `within` as stated, or as the resolver resolves it. A signal left out stays absent, since each supervisor sends `TERM` or the image's own
// by itself (decision [378]).
/// How a kept thing is stopped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Stop", bound = "W: JsonSchema + Default")]
pub struct Stop<W = Option<Duration>> {
    /// Signal sent first.
    pub signal: Option<Signal>,
    /// How long it may take to exit before it is killed.
    #[serde(default)]
    pub within: W,
}

/// A signal that asks a program to stop, by its name without `SIG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "UPPERCASE")]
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Lifetime {
    /// Removed when it stops, or when its session's last connection closes.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "ephemeral", "module": "zirbana", "positional": [] } }))]
    Ephemeral,
    /// Removed once a time passes, which a stated condition renews.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "expiring", "module": "zirbana", "positional": ["time"] } }))]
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

/// What renews an expiring container's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Renew {
    /// An act through the engine, or traffic of the container.
    Activity,
}
