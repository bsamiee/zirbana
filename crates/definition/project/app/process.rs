use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::sync::LazyLock;

use croner::parser::CronParser;
use http::uri::PathAndQuery;
use itertools::{Either, Itertools};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use nonempty_collections::NEVec;
use regex::Regex;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{Error, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::decoding::read;
use crate::errors::{InvalidValue, led};
use crate::literal;
use crate::names::{Key, Name, pattern, text};
use crate::quantities::{Duration, Size};
use crate::schema::{Annotation, record, words};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) static IMPLIED: LazyLock<(Name, Process)> = LazyLock::new(|| (literal!(Name, "web"), Process { .. }));

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROCESSES]

#[record(Default)]
#[schemars(description = "Application process or one-time task. Continuous processes restart after exit.")]
pub struct Process {
    #[schemars(description = "Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.", with = "Option<Vec<String>>", length(min = 1))]
    pub entry: Option<NEVec<String>> = None,
    #[schemars(description = "Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory requested and limited per replica. Omit for no limit.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit.")]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "Number of GPUs required per replica. Omit to request none.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "What runs the command: `continuous`, `release` for once before each release starts, or `seed` for once on a new database of this app.")]
    pub run: Trigger = Trigger::Continuous,
    #[schemars(description = "Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Readiness criteria and shutdown behavior.")]
    pub keep: Lifecycle = Lifecycle { .. },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(with = "f64", description = "CPUs from 0.01 up, whole or in thousandths, such as `2` or `0.5`.", extend("minimum" = 0.01, "multipleOf" = 0.001))]
#[serde(try_from = "f64")]
#[display("{}", f64::from(*self))]
pub struct Cpus(NonZero<u32>);

impl Cpus {
    #[must_use]
    pub fn from_thousandths(count: u32) -> Option<Self> { NonZero::new(count).filter(|count| count.get() >= 10).map(Self) }

    #[must_use]
    pub const fn thousandths(self) -> NonZero<u32> { self.0 }
}

impl From<NonZero<u16>> for Cpus {
    fn from(whole: NonZero<u16>) -> Self { Self(NonZero::<u32>::from(whole).saturating_mul(const { NonZero::new(1000).unwrap() })) }
}

impl TryFrom<f64> for Cpus {
    type Error = InvalidValue;

    fn try_from(count: f64) -> Result<Self, Self::Error> {
        let exact = core::time::Duration::try_from_secs_f64(count).ok().filter(|seconds| seconds.subsec_nanos().is_multiple_of(1_000_000));
        let thousandths = exact.and_then(|seconds| u32::try_from(seconds.as_millis()).ok());
        thousandths.and_then(Self::from_thousandths).ok_or_else(|| InvalidValue::new("a number of CPUs from 0.01 up with three decimals at most, such as `2` or `0.5`", count.to_string()))
    }
}

impl From<Cpus> for f64 {
    fn from(value: Cpus) -> Self { Self::from(value.0.get()) / 1000.0 }
}

impl Serialize for Cpus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let thousandths = self.0.get();
        if thousandths.is_multiple_of(1000) { serializer.serialize_u32(thousandths / 1000) } else { serializer.serialize_f64((*self).into()) }
    }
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
#[schemars(description = "Readiness and shutdown settings for an application process or container.", rename = "Lifecycle", bound = "P: Default, Ready<P>: JsonSchema")]
#[serde(bound(deserialize = "Lifecycle<P>: Default, Ready<P>: Deserialize<'de>", serialize = "Ready<P>: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Lifecycle<P = Option<NonZero<u16>>> {
    #[schemars(description = "Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.")]
    pub ready: Option<Ready<P>> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop = Stop { .. },
}

impl Lifecycle {
    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Lifecycle<NonZero<u16>> { Lifecycle { ready: self.ready.and_then(|ready| ready.at(port)), stop: self.stop } }
}

impl<P> fmt::Display for Lifecycle<P>
where Ready<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { ready, stop: Stop { signal, within } } = self;
        let ready = ready.as_ref().map_or(Either::Left("ready by default"), Either::Right);
        write!(f, "{ready}{}, stop within {within}", led(", stop with ", *signal))
    }
}

// --- [SCHEDULES]

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(with = "String", rename = "github.Cron", description = "Cron expression of GitHub Actions in UTC: minute, hour, day, month and weekday, such as `30 5 * * MON-FRI`.")]
#[as_ref(str)]
pub struct CronExpression(String);

impl FromStr for CronExpression {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        static GRAMMAR: LazyLock<Regex> = LazyLock::new(|| {
            let fields = ["[0-5]?[0-9]", "[01]?[0-9]|2[0-3]", "[0-2]?[0-9]|3[01]", "0?[1-9]|1[0-2]|[A-Za-z]{3}", "0?[0-6]|[A-Za-z]{3}"].map(|value| {
                let entry = format!(r"(?:\*|(?:{value})(?:-(?:{value}))?)(?:/(?:{value}))?");
                format!("{entry}(?:,{entry})*")
            });
            pattern(&fields.join(" "))
        });
        let written = text.split_ascii_whitespace().join(" ");
        let schedule = GRAMMAR.is_match(&written).then(|| written.to_ascii_uppercase().replace("SUN", "0"));
        let parsed = schedule.and_then(|stated| CronParser::builder().sloppy_ranges(true).build().parse(&stated).ok());
        let occurs = parsed.is_some_and(|cron| cron.find_next_occurrence(&ZonedDateTime::new(Timestamp::UNIX_EPOCH, TimeZone::UTC), false).is_ok());
        occurs.then_some(Self(written)).ok_or_else(|| InvalidValue::new("a cron expression such as `30 5 * * MON-FRI`: minute, hour, day, month and weekday from `0` or `SUN` to `6` or `SAT`, on a date that exists", text))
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

    pub(crate) const fn unanswered(&self, port: Option<NonZero<u16>>) -> Option<&'static str> {
        match (self, port) {
            (Self::Notify, _) => Some("runs in a container, where nothing reads `notify`. State a probe of `http`, `tcp` or `exec`"),
            (Self::Probe { probe: Probe::Http(Http { port: None, .. }), .. }, None) => Some("listens on no stated port to ask. State its `port`, or one before the path as in `:8080/health`"),
            (Self::Probe { .. }, _) => None,
        }
    }
}

impl<P> fmt::Display for Ready<P>
where Probe<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Notify => f.write_str("ready after notification"),
            Self::Probe { probe, within } => write!(f, "{probe} ready within {within}"),
        }
    }
}

impl FromStr for Ready {
    type Err = serde_path_to_error::Error<serde_json::Error>;

    fn from_str(text: &str) -> Result<Self, Self::Err> { read(text.as_bytes()) }
}

impl<'de> Deserialize<'de> for Ready {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const EXPECTED: &str = "`notify`, or one probe of `http`, `tcp` or `exec` beside an optional `within`, such as `{\"http\":\"/health\"}`";
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Stated {
            http: Option<Http>,
            tcp: Option<NonZero<u16>>,
            exec: Option<NEVec<String>>,
            #[serde(default = "Ready::within")]
            within: Duration,
        }
        UntaggedEnumVisitor::new()
            .expecting(EXPECTED)
            .string(|word| (word == "notify").then_some(Self::Notify).ok_or_else(|| Error::invalid_value(Unexpected::Str(word), &EXPECTED)))
            .map(|fields| {
                let Stated { http, tcp, exec, within } = fields.deserialize()?;
                match [http.map(Probe::Http), tcp.map(Probe::Tcp), exec.map(Probe::Exec)].into_iter().flatten().at_most_one() {
                    Ok(Some(probe)) => Ok(Self::Probe { probe, within }),
                    Ok(None) => Err(Error::custom(InvalidValue::new(EXPECTED, "no probe"))),
                    Err(several) => Err(Error::custom(InvalidValue::new(EXPECTED, several.format(" and ").to_string()))),
                }
            })
            .deserialize(deserializer)
    }
}

impl JsonSchema for Ready {
    fn schema_name() -> Cow<'static, str> { "Ready".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = <Probe>::json_schema(generator);
        let within = Value::from(generator.subschema_for::<Duration>());
        if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
            forms.iter_mut().filter_map(|form| form.get_mut("properties")?.as_object_mut()).for_each(|fields| {
                fields.insert("within".to_owned(), within.clone());
            });
            forms.insert(0, json!({ "type": "string", "const": Self::Notify, "description": "The program tells systemd itself." }));
        }
        schema.insert("description".to_owned(), "When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers.".into());
        schema
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "lowercase", bound(serialize = "Http<P>: Serialize"))]
pub enum Probe<P = Option<NonZero<u16>>> {
    #[schemars(description = "Ready once an HTTP request answers.")]
    #[display("HTTP {_0}")]
    Http(Http<P>),
    #[schemars(description = "Ready once a port accepts a connection.")]
    #[display("TCP {_0}")]
    Tcp(NonZero<u16>),
    #[schemars(description = "Ready once a command exits with success.")]
    #[display("exec [{}]", _0.iter().format(" "))]
    Exec(#[schemars(with = "Vec<String>", length(min = 1))] NEVec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema)]
#[schemars(description = "HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`.")]
#[schemars(with = "String", rename = "HttpProbe")]
pub struct Http<P = Option<NonZero<u16>>> {
    pub port: P,
    pub path: PathAndQuery,
}

impl FromStr for Http {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parsed = || {
            let (head, path) = text.split_at(text.find('/')?);
            Some(Self { port: head.strip_prefix(':').map(str::parse).transpose().ok()?, path: path.parse().ok()? })
        };
        let kept = parsed().filter(|probe| probe.to_string() == text && !text.contains(char::is_whitespace));
        kept.ok_or_else(|| InvalidValue::new("where an HTTP probe asks: a path such as `/health`, with a port before it where it differs, as in `:9100/health`", text))
    }
}

impl<P> fmt::Display for Http<P>
where P: Copy + Into<Option<NonZero<u16>>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", led(":", self.port.into()), self.path) }
}

// --- [ROUTES]

text! {
    RoutePath("a path such as `/api`, with no query, fragment or space", "/[^?#]*") where |path: &str| !path.contains(char::is_whitespace) && path.parse::<PathAndQuery>().is_ok();
}

// --- [SUPERVISION]

#[record(Default)]
#[schemars(description = "Startup, restart, readiness, and shutdown settings for a daemon.", rename = "Supervision")]
#[schemars(bound = "S: JsonSchema + Default, R: JsonSchema + Default, P: Default, Ready<P>: JsonSchema")]
#[serde(bound(deserialize = "S: Deserialize<'de>, R: Deserialize<'de>, Supervision<S, R, P>: Default, Ready<P>: Deserialize<'de>", serialize = "S: Serialize, R: Serialize, Ready<P>: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Supervision<S = Option<Start>, R = Option<Restart>, P = Option<NonZero<u16>>> {
    #[schemars(description = "Start automatically at login for user daemons and at boot for system daemons.")]
    pub start: S,
    #[schemars(description = "Restart policy after exit. Daemons restart after failure by default.")]
    pub restart: R,
    #[schemars(description = "Maximum number of start attempts. Unlimited by default.")]
    pub attempts: Attempts = Attempts::Unlimited,
    #[schemars(description = "Readiness probe. A daemon is ready at startup by default.")]
    pub ready: Option<Ready<P>> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop = Stop { .. },
}

impl<P> fmt::Display for Supervision<Start, Restart, P>
where Ready<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { start, restart, attempts, ready, stop: Stop { signal, within } } = self;
        let limit = if let Attempts::Count(count) = attempts { Some(format!("{count} starts")) } else { None };
        let ready = ready.as_ref().map_or(Either::Left("ready when started"), Either::Right);
        write!(f, "start {start}, restart {restart}{}, {ready}{}, stop within {within}", led(" with at most ", limit), led(", stop with ", *signal))
    }
}

#[words]
#[schemars(description = "When a daemon starts.")]
pub enum Start {
    #[schemars(description = "Start at system boot.")]
    Boot,
    #[schemars(description = "Start when the user signs in.")]
    Login,
    #[schemars(description = "Start on request.")]
    Manual,
}

#[words]
#[schemars(description = "Restart policy after a daemon exits.")]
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
