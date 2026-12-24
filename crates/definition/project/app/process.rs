use core::cmp::Ordering;
use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::sync::LazyLock;

use croner::parser::{CronParser, Seconds, Year};
use http::uri::{InvalidUri, PathAndQuery};
use itertools::Itertools;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{Error, Unexpected};
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeFromStr, SerializeDisplay, serde_as};

use crate::decoding::{Text, read};
use crate::errors::InvalidValue;
use crate::literal;
use crate::names::{Key, Name};
use crate::quantities::{Duration, Size};
use crate::schema::Annotation;

// --- [VALUES] --------------------------------------------------------------------------

const READY: &str = "`notify`, or one probe of `http`, `tcp`, or `exec` beside an optional `within`";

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
    #[serde_as(as = "Option<Text>")]
    pub entry: Option<NEVec<String>> = None,
    #[schemars(description = "Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory requested and limited per replica. Omit for no limit.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited per replica. Omit for no limit.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Number of GPUs required per replica. Omit to request none.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "What runs the command: `continuous`, `release` for once before each release starts, or `seed` for once on a new database of this app.")]
    pub run: Trigger = Trigger::Continuous,
    #[schemars(description = "Readiness criteria and shutdown behavior.")]
    pub keep: Lifecycle = Lifecycle { .. },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum Trigger {
    #[default]
    #[display("continuously")]
    Continuous,
    #[display("once per release")]
    Release,
    #[display("when database {_0} is created")]
    Seed(#[schemars(transform = Annotation::Key("postgres"))] Key),
}

impl Trigger {
    #[must_use]
    pub const fn is_task(&self) -> bool { matches!(self, Self::Release | Self::Seed(_)) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Readiness and shutdown settings for an application process.")]
#[serde(default, deny_unknown_fields)]
pub struct Lifecycle {
    #[schemars(description = "Readiness probe. A running process is ready by default unless its source supplies a probe.")]
    pub ready: Option<Ready> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop = Stop { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", rename = "Cron", description = "A five-field GitHub Actions cron expression.")]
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
        cron.find_next_occurrence(&ZonedDateTime::new(Timestamp::UNIX_EPOCH, TimeZone::UTC), false).map_err(|_| refusal())?;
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
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting(READY)
            .string(|word| (word == "notify").then_some(Self::Notify).ok_or_else(|| Error::invalid_value(Unexpected::Str(word), &READY)))
            .map(|probes| probes.deserialize::<ProbeOptions<P>>().and_then(|options| Self::try_from(options).map_err(Error::custom)))
            .deserialize(deserializer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, bound = "Http<P>: Deserialize<'de>")]
struct ProbeOptions<P> {
    http: Option<Http<P>>,
    tcp: Option<NonZero<u16>>,
    exec: Option<DeserializeAsWrap<NEVec<String>, Text>>,
    #[serde(default = "Ready::within")]
    within: Duration,
}

impl<P> TryFrom<ProbeOptions<P>> for Ready<P> {
    type Error = InvalidValue;

    fn try_from(ProbeOptions { http, tcp, exec, within }: ProbeOptions<P>) -> Result<Self, Self::Error> {
        let probe = match (http, tcp, exec) {
            (Some(http), None, None) => Probe::Http(http),
            (None, Some(tcp), None) => Probe::Tcp(tcp),
            (None, None, Some(exec)) => Probe::Exec(exec.into_inner()),
            (None, None, None) => return Err(InvalidValue::new(READY, "no probe")),
            (http, tcp, exec) => {
                let stated = [http.map(|_| "http"), tcp.map(|_| "tcp"), exec.map(|_| "exec")];
                return Err(InvalidValue::new(READY, stated.into_iter().flatten().join(" and ")));
            }
        };
        Ok(Self::Probe { probe, within })
    }
}

impl JsonSchema for Ready {
    fn schema_name() -> Cow<'static, str> { "Ready".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        #[derive(JsonSchema)]
        #[schemars(rename_all = "lowercase", description = "When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers.")]
        #[expect(dead_code, reason = "The schema reads each form and no code builds one")]
        enum Form {
            #[schemars(description = "The program tells systemd itself.")]
            Notify,
            #[schemars(untagged, description = "Ready once an HTTP request answers.")]
            Http { http: Http, within: Option<Duration> },
            #[schemars(untagged, description = "Ready once a port accepts a connection.")]
            Tcp { tcp: NonZero<u16>, within: Option<Duration> },
            #[schemars(untagged, description = "Ready once a command exits with success.")]
            Exec {
                #[schemars(length(min = 1))]
                exec: Vec<String>,
                within: Option<Duration>,
            },
        }
        Form::json_schema(generator)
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
#[schemars(with = "String", rename = "HttpProbe")]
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
#[schemars(rename = "Supervision", bound = "S: JsonSchema + Default, R: JsonSchema + Default, P: Default, Ready<P>: JsonSchema")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Maximum start attempts. Accepts a positive count or `unlimited`.")]
#[serde(rename_all = "lowercase", expecting = "expected `unlimited`, or a count above zero")]
pub enum Attempts {
    #[schemars(description = "Retry without an attempt limit.")]
    Unlimited,
    #[serde(untagged)]
    Count(NonZero<u32>),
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
