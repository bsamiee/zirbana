use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::sync::LazyLock;

use croner::parser::{CronParser, Seconds, Year};
use http::uri::PathAndQuery;
use itertools::Itertools;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use nonempty_collections::NEVec;
use regex::Regex;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{Error, Unexpected};
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::decoding::read;
use crate::errors::{InvalidValue, led};
use crate::literal;
use crate::names::{Key, Name, pattern};
use crate::quantities::{Duration, Size};
use crate::schema::{Annotation, record, words};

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

#[record(Default)]
#[schemars(description = "Application process or one-time task. Continuous processes restart after exit.")]
pub struct Process {
    #[schemars(description = "Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.", with = "Option<Vec<String>>", length(min = 1))]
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

#[record(Default, derive_more::Display)]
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

#[record(Default)]
#[schemars(description = "Readiness and shutdown settings for an application process.")]
pub struct Lifecycle {
    #[schemars(description = "Readiness probe. A running process is ready by default unless its source supplies a probe.")]
    pub ready: Option<Ready> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop = Stop { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(with = "String", rename = "github.Cron", description = "A five-field GitHub Actions cron expression.")]
#[as_ref(str)]
pub struct CronExpression(String);

impl FromStr for CronExpression {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const NUMBERS: &str = "[0-9*,/-]+";
        const NAMES: &str = "[0-9*,/-]*(?:[A-Za-z]{3}[0-9*,/-]+)*(?:[A-Za-z]{3})?";
        static FIELDS: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("{NUMBERS} {NUMBERS} {NUMBERS} {NAMES} {NAMES}")));
        let refusal = || InvalidValue::new("a five-field GitHub Actions cron expression", text);
        let written = text.split_ascii_whitespace().join(" ");
        let listed = written.split(' ').any(|field| field.contains(',') && field.split(',').contains(&"*"));
        let bounds = written.rsplit(' ').next().into_iter().flat_map(|weekday| weekday.split(',')).flat_map(|entry| entry.split('/').next().unwrap_or(entry).split('-'));
        let past = bounds.filter_map(|bound| bound.parse::<u16>().ok()).any(|weekday| weekday > 6);
        (FIELDS.is_match(&written) && !listed && !past).ok_or_else(refusal)?;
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

    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Option<Ready<NonZero<u16>>> {
        let Self::Probe { probe, within } = self else { return Some(Ready::Notify) };
        let probe = match probe {
            Probe::Http(Http { port: stated, path }) => Probe::Http(Http { port: stated.or(port)?, path }),
            Probe::Tcp(accepting) => Probe::Tcp(accepting),
            Probe::Exec(command) => Probe::Exec(command),
        };
        Some(Ready::Probe { probe, within })
    }

    pub(crate) fn unanswered(&self, port: Option<NonZero<u16>>) -> Option<&'static str> {
        match self {
            Self::Notify => Some("runs in a container, where nothing reads `notify`. State a probe of `http`, `tcp` or `exec`"),
            Self::Probe { .. } => self.clone().at(port).is_none().then_some("listens on no stated port to ask. State its `port`, or one before the path as in `:8080/health`"),
        }
    }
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
    exec: Option<NEVec<String>>,
    #[serde(default = "Ready::within")]
    within: Duration,
}

impl<P> TryFrom<ProbeOptions<P>> for Ready<P> {
    type Error = InvalidValue;

    fn try_from(ProbeOptions { http, tcp, exec, within }: ProbeOptions<P>) -> Result<Self, Self::Error> {
        let probe = match (http, tcp, exec) {
            (Some(http), None, None) => Probe::Http(http),
            (None, Some(tcp), None) => Probe::Tcp(tcp),
            (None, None, Some(exec)) => Probe::Exec(exec),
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
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", led(":", self.port.into()), self.path) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, derive_more::AsRef, derive_more::Display)]
#[as_ref(str)]
pub struct HttpPath(Cow<'static, str>);

impl HttpPath {
    #[must_use]
    pub const fn from_static(path: &'static str) -> Self {
        assert!(matches!(path.as_bytes(), [b'/', ..]), "a path from `/`");
        Self(Cow::Borrowed(path))
    }
}

impl FromStr for HttpPath {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let spoken = s.starts_with('/') && !s.contains(|character: char| character.is_whitespace() || character.is_control());
        let kept = spoken && PathAndQuery::from_str(s).is_ok_and(|target| target.as_str() == s);
        kept.then(|| Self(s.to_owned().into())).ok_or_else(|| InvalidValue::new("a path: a valid URI path and optional query from `/`, with no whitespace and no control character", s))
    }
}

// --- [SUPERVISION]

#[record(Default)]
#[schemars(description = "Startup, restart, readiness, and shutdown settings for a daemon or container.", rename = "Supervision")]
#[schemars(bound = "S: JsonSchema + Default, R: JsonSchema + Default, P: Default, Ready<P>: JsonSchema")]
#[serde(bound(deserialize = "S: Deserialize<'de>, R: Deserialize<'de>, Supervision<S, R, P>: Default, Ready<P>: Deserialize<'de>", serialize = "S: Serialize, R: Serialize, Ready<P>: Serialize"))]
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
        let limited = if let Attempts::Count(count) = attempts { format!(" with at most {count} starts") } else { String::new() };
        let ready = ready.as_ref().map_or_else(|| "ready when started".to_owned(), ToString::to_string);
        write!(f, "start {start}, restart {restart}{limited}, {ready}{}, stop within {within}", led(", stop with ", *signal))
    }
}

#[words]
#[schemars(description = "When a daemon or container starts.")]
pub enum Start {
    #[schemars(description = "Start at system boot.")]
    Boot,
    #[schemars(description = "Start when the user signs in.")]
    Login,
    #[schemars(description = "Start on request.")]
    Manual,
}

#[words]
#[schemars(description = "Restart policy after a daemon or container exits.")]
pub enum Restart {
    #[schemars(description = "Leave it stopped after exit.")]
    Never,
    #[schemars(description = "Restart after a failed exit.")]
    OnFailure,
    #[schemars(description = "Restart after every exit.")]
    Always,
}

#[record(Copy)]
#[schemars(description = "Maximum start attempts. Accepts a positive count or `unlimited`.")]
#[serde(expecting = "expected `unlimited`, or a count above zero")]
pub enum Attempts {
    #[schemars(description = "Retry without an attempt limit.")]
    Unlimited,
    #[serde(untagged)]
    Count(NonZero<u32>),
}

#[record(Default, Copy)]
#[schemars(description = "Shutdown signal and time before forced termination.")]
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
    match Option::<HttpPath>::deserialize(deserializer)? {
        Some(path) if path.as_ref().contains('?') => Err(D::Error::custom(InvalidValue::new("a route path from `/` without a query string", path.to_string()))),
        path => Ok(path),
    }
}
