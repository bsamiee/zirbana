use core::cmp::Ordering;
use core::fmt;
use core::num::{NonZero, TryFromIntError};
use core::str::FromStr;
use std::borrow::Cow;
use std::sync::LazyLock;

use croner::parser::{CronParser, Seconds, Year};
use http::uri::{InvalidUri, PathAndQuery};
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, MapAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeAs, DeserializeFromStr, SerializeDisplay, serde_as};

use crate::decoding::{ExternallyTagged, Tagged, Text, read};
use crate::errors::InvalidValue;
use crate::literal;
use crate::names::{Key, Name};
use crate::quantities::{Duration, Size};
use crate::resource::database_reference;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) static IMPLIED: LazyLock<(Name, Process)> = LazyLock::new(|| (literal!(Name, "web"), Process { .. }));

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Port: Copy + Into<Option<NonZero<u16>>> {
    const EXPECTED: &'static str;

    fn stated(port: Option<NonZero<u16>>) -> Option<Self>;
}

impl Port for Option<NonZero<u16>> {
    const EXPECTED: &'static str = "where an HTTP probe asks: a path from `/`, with an optional `:<port>` before it";

    fn stated(port: Option<NonZero<u16>>) -> Option<Self> { Some(port) }
}

impl Port for NonZero<u16> {
    const EXPECTED: &'static str = "where a resolved HTTP probe asks: `:<port>`, then a path from `/`";

    fn stated(port: Option<NonZero<u16>>) -> Option<Self> { port }
}

// --- [PROCESSES]

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Application process or one-time task. Continuous processes restart after exit.")]
#[serde(default, deny_unknown_fields)]
pub struct Process {
    #[schemars(description = "Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub entry: Option<NEVec<String>> = None,
    #[schemars(description = "Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory requested and limited per replica. Omit for no limit.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited per replica. Omit for no limit.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Number of GPUs required per replica. Omit to request none.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Choose continuous execution, a task that runs once per release, or a seed task for an app-local PostgreSQL request.")]
    pub once: Once = Once::Continuous,
    #[schemars(description = "Readiness criteria and shutdown behavior.")]
    pub keep: Lifecycle = Lifecycle { .. },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, derive_more::Display)]
pub enum Once {
    #[default]
    #[display("continuously")]
    Continuous,
    #[display("once per release")]
    Release,
    #[display("when database {database} is created")]
    Seed { database: Key },
}

impl Once {
    #[must_use]
    pub const fn is_task(&self) -> bool { matches!(self, Self::Release | Self::Seed { .. }) }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[schemars(inline)]
enum Task<K = Key> {
    Seed {
        #[schemars(transform = database_reference())]
        database: K,
    },
}

impl JsonSchema for Once {
    fn schema_name() -> Cow<'static, str> { Cow::Borrowed(stringify!(Once)) }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let seed = generator.subschema_for::<Task>();
        json_schema!({ "oneOf": [{ "type": "boolean" }, seed] })
    }
}

impl<'de> Deserialize<'de> for Once {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl<'de> Tagged<'de> for Once {
    const EXPECTED: &'static str = "a boolean for continuous or release execution, or a seed naming its database";

    fn boolean<E: Error>(enabled: bool) -> Result<Self, E> { Ok(if enabled { Self::Release } else { Self::Continuous }) }

    fn entries<A: MapAccess<'de>>(map: A) -> Result<Self, A::Error> { Task::deserialize(MapAccessDeserializer::new(map)).map(|Task::Seed { database }| Self::Seed { database }) }
}

impl Serialize for Once {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Continuous | Self::Release => serializer.serialize_bool(self.is_task()),
            Self::Seed { database } => Task::Seed { database }.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Readiness and shutdown settings for an application process.")]
#[serde(default, deny_unknown_fields)]
#[schemars(rename = "Steady")]
pub struct Lifecycle {
    #[schemars(description = "Readiness probe. A running process is ready by default unless its source supplies a probe.")]
    pub ready: Option<Ready> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop = Stop { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", rename = "Cron5", description = "A five-field GitHub Actions cron expression.")]
pub struct CronExpression(String);

impl AsRef<str> for CronExpression {
    fn as_ref(&self) -> &str { &self.0 }
}

impl FromStr for CronExpression {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refusal = || InvalidValue::new("a five-field GitHub Actions cron expression", text);
        let mut fields = text.split_ascii_whitespace();
        let [minute, hour, day, month, weekday] = fields.next_chunk().map_err(|_| refusal())?;
        let ordinary = |byte| matches!(byte, b'0'..=b'9' | b'*' | b',' | b'-' | b'/');
        let named = |field: &str| {
            field.bytes().all(|byte| ordinary(byte) || byte.is_ascii_alphabetic())
                && field.split(|character: char| !character.is_ascii_alphabetic()).filter(|word| !word.is_empty()).all(|word| word.len() == 3)
        };
        let list_ok = |field: &str| !field.contains(',') || field.split(',').all(|entry| entry != "*");
        let weekday_ok = !weekday.split(',').any(|entry| entry.split_once('/').map_or(entry, |(base, _)| base).split('-').any(|bound| bound.parse::<u16>().is_ok_and(|value| value > 6)));
        let supported = fields.next().is_none()
            && [minute, hour, day].into_iter().all(|field| field.bytes().all(ordinary))
            && [month, weekday].into_iter().all(named)
            && [minute, hour, day, month, weekday].into_iter().all(list_ok)
            && weekday_ok;
        supported.ok_or_else(refusal)?;
        let written = [minute, hour, day, month, weekday].join(" ");
        let cron = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build().parse(&written).map_err(|_| refusal())?;
        let reachable = cron.pattern.is_dom_wildcard()
            || !cron.pattern.is_dow_wildcard()
            || cron.pattern.days.values().first().is_some_and(|&earliest| {
                cron.pattern.months.values().into_iter().any(|month_number| {
                    let limit = match month_number {
                        2 => 29,
                        4 | 6 | 9 | 11 => 30,
                        _ => 31,
                    };
                    earliest <= limit
                })
            });
        reachable.ok_or_else(refusal)?;
        Ok(Self(written))
    }
}

// --- [READINESS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase", bound = "Probe<P>: Serialize")]
#[expect(unevaluated_default_field_value, reason = "The default names no type parameter, so every instance evaluates it alike")]
pub enum Ready<P = Option<NonZero<u16>>> {
    Notify,
    #[serde(untagged)]
    Probe {
        #[serde(flatten)]
        probe: Probe<P>,
        within: Duration = Ready::within(),
    },
}

impl Ready {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }
}

impl<P: Port> fmt::Display for Ready<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Notify => f.write_str("ready after notification"),
            Self::Probe { probe, within } => write!(f, "{probe} ready within {within}"),
        }
    }
}

impl<P> FromStr for Ready<P>
where P: Port
{
    type Err = serde_path_to_error::Error<serde_json::Error>;

    fn from_str(s: &str) -> Result<Self, Self::Err> { read(s.as_bytes()) }
}

impl<'de, P: Port> Deserialize<'de> for Ready<P> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl JsonSchema for Ready {
    fn schema_name() -> Cow<'static, str> { "Ready".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut within = generator.subschema_for::<Duration>();
        within.insert("description".to_owned(), "How long a start may take to pass its probe: 60 seconds unless stated.".into());
        let probe = |key: &str, description: &str, mut asked: Schema, field: &str| {
            asked.insert("description".to_owned(), field.into());
            json_schema!({ "description": description, "type": "object", "properties": { key: asked, "within": within }, "additionalProperties": false, "required": [key] })
        };
        let (http, tcp) = (generator.subschema_for::<Http>(), generator.subschema_for::<NonZero<u16>>());
        let exec = json_schema!({ "type": "array", "items": { "type": "string" }, "minItems": 1 });
        json_schema!({
            "description": "When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers.",
            "anyOf": [
                { "description": "The program tells systemd itself.", "type": "string", "const": "notify" },
                probe("http", "Ready once an HTTP request answers.", http, "Where the request goes."),
                probe("tcp", "Ready once a port accepts a connection.", tcp, "Port that accepts."),
                probe("exec", "Ready once a command exits with success.", exec, "Command that succeeds."),
            ],
        })
    }
}

impl<'de, P> Tagged<'de> for Ready<P>
where P: Port
{
    const EXPECTED: &'static str = "`notify`, or one probe of `http`, `tcp`, or `exec` beside an optional `within`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        (word == "notify").then_some(Self::Notify).ok_or_else(|| E::invalid_value(Unexpected::Str(word), &Self::EXPECTED))
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, bound = "Http<P>: Deserialize<'de>")]
        struct Stated<P> {
            #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
            http: Option<Http<P>>,
            #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
            tcp: Option<NonZero<u16>>,
            #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
            exec: Option<DeserializeAsWrap<NEVec<String>, Text>>,
            #[serde(default = "Ready::within")]
            within: Duration,
        }
        let Stated { http, tcp, exec, within } = Stated::<P>::deserialize(MapAccessDeserializer::new(map))?;
        let probe = match (http, tcp, exec) {
            (Some(http), None, None) => Ok(Probe::Http(http)),
            (None, Some(tcp), None) => Ok(Probe::Tcp(tcp)),
            (None, None, Some(exec)) => Ok(Probe::Exec(exec.into_inner())),
            (_, _, _) => Err(A::Error::invalid_value(Unexpected::Map, &Self::EXPECTED)),
        }?;
        Ok(Self::Probe { probe, within })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase", bound = "Http<P>: Serialize")]
#[display(bound(P: Port))]
pub enum Probe<P = Option<NonZero<u16>>> {
    #[display("HTTP {_0}")]
    Http(Http<P>),
    #[display("TCP {_0}")]
    Tcp(NonZero<u16>),
    #[display("exec [{}]", _0.iter().format(" "))]
    Exec(NEVec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema)]
#[schemars(description = "HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`.")]
#[schemars(with = "String", rename = "Http")]
pub struct Http<P = Option<NonZero<u16>>> {
    pub port: P,
    pub path: HttpPath,
}

impl<P> FromStr for Http<P>
where P: Port
{
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidValue::new(P::EXPECTED, s);
        let (head, path) = s.split_at(s.find('/').ok_or_else(refused)?);
        let port = match head.strip_prefix(':') {
            None if head.is_empty() => Ok(None),
            Some(digits)
                if digits.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(port) = digits.parse() =>
                Ok(Some(port)),
            None | Some(_) => Err(refused()),
        }?;
        Ok(Self { port: P::stated(port).ok_or_else(refused)?, path: path.parse()? })
    }
}

impl<P> fmt::Display for Http<P>
where P: Port
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { port, path } = self;
        Into::<Option<NonZero<u16>>>::into(*port).iter().try_for_each(|port| write!(f, ":{port}"))?;
        write!(f, "{path}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
pub struct HttpPath(PathAndQuery);

impl HttpPath {
    pub(crate) fn has_query(&self) -> bool { self.0.query().is_some() }

    #[must_use]
    pub const fn from_static(path: &'static str) -> Self {
        assert!(matches!(path.as_bytes(), [b'/', ..]), "a path from `/`");
        Self(PathAndQuery::from_static(path))
    }
}

impl FromStr for HttpPath {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let spoken = s.starts_with('/') && !s.chars().any(|character| character.is_whitespace() || character.is_control());
        match PathAndQuery::from_str(s) {
            Ok(target) if spoken && target.as_str() == s => Ok(Self(target)),
            Ok(_) | Err(InvalidUri { .. }) => Err(InvalidValue::new("a path: a valid URI path and optional query from `/`, with no whitespace and no control character", s)),
        }
    }
}

impl AsRef<str> for HttpPath {
    fn as_ref(&self) -> &str { self.0.as_str() }
}

impl PartialOrd for HttpPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Ord for HttpPath {
    fn cmp(&self, other: &Self) -> Ordering { self.0.as_str().cmp(other.0.as_str()) }
}

// --- [SUPERVISION]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Startup, restart, readiness, and shutdown settings for a daemon or container.")]
#[serde(default, deny_unknown_fields)]
#[serde(bound(deserialize = "S: Deserialize<'de>, R: Deserialize<'de>, Supervision<S, R, P>: Default, Ready<P>: Deserialize<'de>", serialize = "S: Serialize, R: Serialize, Ready<P>: Serialize"))]
#[schemars(rename = "Keep", bound = "S: JsonSchema + Default, R: JsonSchema + Default, P: Default, Ready<P>: JsonSchema")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Supervision<S = Option<Start>, R = Option<Restart>, P = Option<NonZero<u16>>> {
    #[schemars(description = "Start automatically at login for user daemons and at boot for system daemons and persistent containers. Ephemeral containers start on request.")]
    pub start: S,
    #[schemars(description = "Restart policy after exit. Daemons restart after failure, persistent containers restart after any exit, and ephemeral containers run \
        once by default.")]
    pub restart: R,
    #[schemars(description = "Maximum number of start attempts. Unlimited by default.")]
    pub attempts: Attempts = Attempts::Unlimited,
    #[schemars(description = "Readiness probe. A daemon or container is ready at startup by default.")]
    pub ready: Option<Ready<P>> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop = Stop { .. },
}

impl<P: Port> fmt::Display for Supervision<Start, Restart, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { start, restart, attempts, ready, stop: Stop { signal, within } } = self;
        write!(f, "start {start}, restart {restart}")?;
        if let Attempts::Count(count) = attempts {
            write!(f, " at most {count} times")?;
        }
        match ready {
            Some(ready) => write!(f, ", {ready}"),
            None => f.write_str(", ready when started"),
        }?;
        signal.iter().try_for_each(|signal| write!(f, ", stop with {signal}"))?;
        write!(f, ", stop within {within}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "When a daemon or container starts.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Start {
    #[schemars(description = "Start at system boot.")]
    Boot,
    #[schemars(description = "Start when the user signs in.")]
    Login,
    #[schemars(description = "Start on request.")]
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Restart policy after a daemon or container exits.")]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Restart {
    #[schemars(description = "Leave it stopped after exit.")]
    Never,
    #[schemars(description = "Restart after a failed exit.")]
    OnFailure,
    #[schemars(description = "Restart after every exit.")]
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema, strum::EnumString, strum::AsRefStr)]
#[schemars(description = "Maximum start attempts. Accepts a positive count or `unlimited`.")]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Attempts {
    #[schemars(description = "Retry without an attempt limit.")]
    Unlimited,
    #[serde(untagged)]
    #[strum(disabled)]
    Count(NonZero<u32>),
}

impl<'de> Deserialize<'de> for Attempts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        struct Counted;

        impl Visitor<'_> for Counted {
            type Value = Attempts;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "`{}`, or a count above zero", Attempts::Unlimited.as_ref()) }

            fn visit_str<E>(self, v: &str) -> Result<Attempts, E>
            where E: Error {
                v.parse().map_err(|strum::ParseError::VariantNotFound| E::invalid_value(Unexpected::Str(v), &self))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Attempts, E>
            where E: Error {
                match u32::try_from(v).map(NonZero::new) {
                    Ok(Some(count)) => Ok(Attempts::Count(count)),
                    Ok(None) | Err(TryFromIntError { .. }) => Err(E::invalid_value(Unexpected::Unsigned(v), &self)),
                }
            }
        }

        deserializer.deserialize_any(Counted)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Shutdown signal and time before forced termination.")]
#[serde(default, deny_unknown_fields)]
pub struct Stop {
    #[schemars(description = "Initial shutdown signal. Defaults to `TERM` or the container image's stop signal.")]
    pub signal: Option<Signal> = None,
    #[schemars(description = "Grace period before forced termination. Defaults to 10 seconds.")]
    pub within: Duration = Self::within(),
}

impl Stop {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(10).unwrap() }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Shutdown signal name without the `SIG` prefix.")]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn optional_route_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<HttpPath>, D::Error> {
    let path = Option::<HttpPath>::deserialize(deserializer)?;
    match path {
        Some(path) if path.has_query() => Err(D::Error::custom(InvalidValue::new("a route path from `/` without a query string", path.to_string()))),
        path => Ok(path),
    }
}
