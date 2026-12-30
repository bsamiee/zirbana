use core::{fmt, num::NonZero, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, sync::LazyLock};

use http::uri::PathAndQuery;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_with::{DeserializeFromStr, FromInto, SerializeDisplay, SetPreventDuplicates};
use zirbana_service_manager::supervision::{Check, Reload, Stop};

use crate::app::api::Api;
use crate::decoding::{read, variables};
use crate::errors::{InvalidValue, Refusal, Site, prefixed};
use crate::file::{ContentOrFile, FilePath, MountPath, ProgramFile};
use crate::literal;
use crate::names::{Folder, Key, Name, PATH, parse_path};
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Address, Id, Kind};
use crate::schedule::Schedule;
use crate::schema::{Annotation, record};
use crate::values::ProgramEnvironment;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) static IMPLIED: LazyLock<(Name, Process)> = LazyLock::new(|| (literal!(Name, "web"), Process::default()));

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROCESSES]

#[record(Default)]
#[schemars(description = "Application process or one-time task. Continuous processes restart after exit.")]
pub struct Process {
    #[schemars(description = "Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub entry: Option<NEVec<String>> = None,
    #[schemars(description = "Environment values for this process. These replace app environment values under the same variable names.")]
    #[serde(deserialize_with = "variables", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "Files for this process, by absolute path in its container. These replace app files at the same path.")]
    #[schemars(with = "BTreeMap<FilePath, ContentOrFile>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<ContentOrFile>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<FilePath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone.")]
    pub api: Option<Api> = None,
    #[schemars(description = "Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.")]
    #[schemars(transform = Annotation::Reference(vec!["process", "container", "daemon"]))]
    #[serde_as(as = "SetPreventDuplicates<_>")]
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub after: BTreeSet<Address> = BTreeSet::new(),
    #[schemars(description = "Memory requested and limited per replica. Omit for no limit.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit.")]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "Number of GPUs required per replica. Omit to request none.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Named volumes by absolute path in the container.")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>> = BTreeMap::new(),
    #[schemars(description = "Run continuously, once per release, as a seed for a new database, on a schedule, or on request.")]
    pub run: Trigger = Trigger::Continuous,
    #[schemars(description = "Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Folder> = Vec::new(),
    #[schemars(description = "Development server to run in place of `entry` under `up`, such as `[\"pnpm\", \"dev\"]`. It gets edited files in place and reloads by itself. \
        By default an edited version starts beside the running one and takes over once it is ready.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub develop: Option<NEVec<String>> = None,
    #[schemars(description = "Readiness, liveness and shutdown behavior.")]
    pub keep: Lifecycle,
}

#[record(derive_more::Display)]
#[schemars(inline)]
pub enum Trigger {
    #[display("continuously")]
    Continuous,
    #[display("once per release")]
    Release,
    #[display("when database {_0} is created")]
    Seed(#[schemars(transform = Annotation::Key("postgres"))] Key),
    #[display("on schedule {}", _0.cron)]
    Schedule(Schedule),
    #[display("on request")]
    Manual,
}

impl Trigger {
    #[must_use]
    pub const fn is_task(&self) -> bool { !matches!(self, Self::Continuous) }

    #[must_use]
    pub const fn is_deferred(&self) -> bool { matches!(self, Self::Schedule(_) | Self::Manual) }
}

#[record]
#[serde(default)]
#[schemars(description = "Readiness, liveness and shutdown settings for an application process or container.", rename = "Lifecycle", bound = "Ready<P>: JsonSchema, Live<P>: JsonSchema")]
#[serde(bound(deserialize = "Lifecycle<P>: Default, Ready<P>: Deserialize<'de>, Live<P>: Deserialize<'de>", serialize = "Ready<P>: Serialize, Live<P>: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Lifecycle<P = Option<NonZero<u16>>> {
    #[schemars(description = "Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.")]
    pub ready: Option<Ready<P>> = None,
    #[schemars(description = "Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. \
        Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe.")]
    pub live: Option<Live<P>> = None,
    #[schemars(description = "How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.")]
    pub reload: Option<Reload> = None,
    #[schemars(description = "Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. \
        Defaults to the grace period of `stop`.")]
    pub drain: Option<Duration> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop<Duration>,
}

impl<P> Default for Lifecycle<P> {
    fn default() -> Self { Self { stop: Stop::default(), .. } }
}

impl Lifecycle {
    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Lifecycle<NonZero<u16>> {
        let Self { ready, live, reload, drain, stop } = self;
        Lifecycle { ready: ready.and_then(|ready| ready.at(port)), live: live.and_then(|live| live.at(port)), reload, drain, stop }
    }

    pub(crate) fn faults(&self, at: &Site, task: bool, port: Option<NonZero<u16>>, timeout: Option<Duration>) -> impl Iterator<Item = Refusal> + use<> {
        let probed = |probe: Option<&Probe>| match (probe, task) {
            (None, _) => None,
            (Some(_), true) => Some("a task runs to completion and takes no probe".to_owned()),
            (Some(probe), false) => probe.fault(port).map(str::to_owned),
        };
        at.faults([
            (&["port"], (task && port.is_some()).then(|| "a task listens on no port".to_owned())),
            (&["timeout"], (!task && timeout.is_some()).then(|| "only a task ends. State `run`, or drop the time limit".to_owned())),
            (&["keep", "ready"], probed(self.ready.as_ref().map(|ready| &ready.probe))),
            (&["keep", "live"], probed(self.live.as_ref().map(|live| &live.probe))),
            (&["keep", "reload"], (task && self.reload.is_some()).then(|| "a task runs once and has nothing to reload".to_owned())),
            (&["keep", "drain"], (self.drain.is_some() && port.is_none()).then(|| "nothing connects to a program without a `port`".to_owned())),
        ])
    }
}

impl<P> Lifecycle<P> {
    #[must_use]
    pub fn drains_within(&self) -> Duration { self.drain.unwrap_or(self.stop.within) }

    #[must_use]
    pub fn starts_within(&self) -> Duration { self.ready.as_ref().map_or(Ready::within(), |ready| ready.within) }
}

impl<P> fmt::Display for Lifecycle<P>
where
    Ready<P>: fmt::Display,
    Live<P>: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { ready, live, drain, stop: Stop { signal, within }, .. } = self;
        let ready = ready.as_ref().map_or(Either::Left("ready by default"), Either::Right);
        write!(f, "{ready}{}{}{}, stop within {within}", prefixed(", ", live.as_ref()), prefixed(", drain within ", *drain), prefixed(", stop with ", *signal))
    }
}

// --- [PROBES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Rewrite)]
#[serde(bound = "Probe<P>: Serialize")]
#[expect(unevaluated_default_field_value, reason = "The default names no type parameter, so every instance evaluates it alike")]
pub struct Ready<P = Option<NonZero<u16>>> {
    #[serde(flatten)]
    pub probe: Probe<P>,
    pub within: Duration = Ready::within(),
}

impl Ready {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }

    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Option<Ready<NonZero<u16>>> { Some(Ready { probe: self.probe.at(port)?, within: self.within }) }
}

impl<P> fmt::Display for Ready<P>
where Probe<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{} ready within {}", self.probe, self.within) }
}

impl FromStr for Ready {
    type Err = serde_path_to_error::Error<serde_json::Error>;

    fn from_str(text: &str) -> Result<Self, Self::Err> { read(text.as_bytes()) }
}

impl<'de> Deserialize<'de> for Ready {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Declared {
            http: Option<Http>,
            grpc: Option<Grpc>,
            tcp: Option<NonZero<u16>>,
            exec: Option<NEVec<String>>,
            #[serde(default = "Ready::within")]
            within: Duration,
        }
        let Declared { http, grpc, tcp, exec, within } = Declared::deserialize(deserializer)?;
        Ok(Self { probe: Probe::one(http, grpc, tcp, exec).map_err(Error::custom)?, within })
    }
}

impl<P> JsonSchema for Ready<P>
where Probe<P>: JsonSchema
{
    fn schema_name() -> Cow<'static, str> { "Ready".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let within = generator.subschema_for::<Duration>();
        Probe::<P>::beside(generator, "The workload is ready once the probe answers.", [("within", "Time to become ready after a start. Defaults to `1m`.", within)])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Rewrite)]
#[serde(bound = "Probe<P>: Serialize")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Live<P = Option<NonZero<u16>>> {
    #[serde(flatten)]
    pub probe: Probe<P>,
    pub every: Duration = <Live>::EVERY,
    pub within: Duration = <Live>::WITHIN,
    pub failures: NonZero<u32> = <Live>::FAILURES,
}

impl Live {
    pub const EVERY: Duration = Duration::from_secs(const { NonZero::new(10).unwrap() });
    pub const WITHIN: Duration = Duration::from_secs(const { NonZero::new(2).unwrap() });
    pub const FAILURES: NonZero<u32> = const { NonZero::new(3).unwrap() };

    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Option<Live<NonZero<u16>>> {
        let Self { probe, every, within, failures } = self;
        Some(Live { probe: probe.at(port)?, every, within, failures })
    }
}

impl<P> fmt::Display for Live<P>
where Probe<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { probe, every, within, failures } = self;
        write!(f, "restart after {failures} failures of {probe} every {every}, each within {within}")
    }
}

impl<'de> Deserialize<'de> for Live {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Liveness::deserialize(deserializer)? {
            Liveness::Probe(live) => Ok(live),
            Liveness::Notify(_) => Err(Error::custom("only a daemon notifies its service manager. State one probe of `http`, `grpc`, `tcp` or `exec`")),
        }
    }
}

impl<P> JsonSchema for Live<P>
where Probe<P>: JsonSchema
{
    fn schema_name() -> Cow<'static, str> { "Live".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (time, count) = (generator.subschema_for::<Duration>(), generator.subschema_for::<NonZero<u32>>());
        Probe::<P>::beside(generator, "The workload is restarted once the probe has failed this many times in a row.", [
            ("every", "Time between two probes. Defaults to `10s`.", time.clone()),
            ("within", "Time one probe has to pass. Defaults to `2s`.", time),
            ("failures", "Failures in a row before the restart. Defaults to 3.", count),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display, crate::Rewrite)]
#[serde(rename_all = "lowercase", bound(serialize = "Live<P>: Serialize"))]
#[schemars(rename = "Liveness", bound = "Live<P>: JsonSchema")]
pub enum Liveness<P = Option<NonZero<u16>>> {
    #[schemars(description = "Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence.")]
    #[display("restart after {_0} without a notification")]
    Notify(Duration),
    #[serde(untagged)]
    Probe(Live<P>),
}

impl Liveness {
    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Option<Liveness<NonZero<u16>>> {
        match self {
            Self::Notify(silence) => Some(Liveness::Notify(silence)),
            Self::Probe(live) => live.at(port).map(Liveness::Probe),
        }
    }
}

impl<'de> Deserialize<'de> for Liveness {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Declared {
            notify: Option<Duration>,
            http: Option<Http>,
            grpc: Option<Grpc>,
            tcp: Option<NonZero<u16>>,
            exec: Option<NEVec<String>>,
            every: Option<Duration>,
            within: Option<Duration>,
            failures: Option<NonZero<u32>>,
        }
        match Declared::deserialize(deserializer)? {
            Declared { notify: Some(silence), http: None, grpc: None, tcp: None, exec: None, every: None, within: None, failures: None } => Ok(Self::Notify(silence)),
            Declared { notify: Some(_), .. } => Err(Error::custom("`notify` states its time alone, with no probe beside it")),
            Declared { notify: None, http, grpc, tcp, exec, every, within, failures } => Ok(Self::Probe(Live {
                probe: Probe::one(http, grpc, tcp, exec).map_err(Error::custom)?,
                every: every.unwrap_or(<Live>::EVERY),
                within: within.unwrap_or(<Live>::WITHIN),
                failures: failures.unwrap_or(<Live>::FAILURES),
            })),
        }
    }
}

macro_rules! resolved {
    ($($probe:ident),+ $(,)?) => {$(
        impl<'de> Deserialize<'de> for $probe<NonZero<u16>> {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                <$probe>::deserialize(deserializer)?.at(None).ok_or_else(|| Error::custom("the probe of a placed program states its port, as in `:8080/health`"))
            }
        }
    )+};
}

resolved!(Ready, Live, Liveness);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display, crate::Rewrite)]
#[serde(rename_all = "lowercase", bound(serialize = "Http<P>: Serialize, Grpc<P>: Serialize"))]
pub enum Probe<P = Option<NonZero<u16>>> {
    #[schemars(description = "Passes once an HTTP request answers.")]
    #[display("HTTP {_0}")]
    Http(Http<P>),
    #[schemars(description = "Passes once the gRPC health service of the server answers `SERVING`.")]
    #[display("gRPC {_0}")]
    Grpc(Grpc<P>),
    #[schemars(description = "Passes once a port accepts a connection.")]
    #[display("TCP {_0}")]
    Tcp(NonZero<u16>),
    #[schemars(description = "Passes once a command exits with success.")]
    #[display("exec [{}]", _0.iter().format(" "))]
    Exec(#[schemars(with = "Vec<String>", length(min = 1))] NEVec<String>),
}

impl Probe {
    fn one(http: Option<Http>, grpc: Option<Grpc>, tcp: Option<NonZero<u16>>, exec: Option<NEVec<String>>) -> Result<Self, InvalidValue> {
        let declared = [http.map(Self::Http), grpc.map(Self::Grpc), tcp.map(Self::Tcp), exec.map(Self::Exec)].into_iter().flatten().exactly_one();
        declared.map_err(|_| InvalidValue::withheld("one probe of `http`, `grpc`, `tcp` or `exec` beside its times, such as `{\"http\":\"/health\"}`"))
    }

    fn at(self, port: Option<NonZero<u16>>) -> Option<Probe<NonZero<u16>>> {
        Some(match self {
            Self::Http(Http { port: declared, path }) => Probe::Http(Http { port: declared.or(port)?, path }),
            Self::Grpc(Grpc { port: declared, service }) => Probe::Grpc(Grpc { port: declared.or(port)?, service }),
            Self::Tcp(accepting) => Probe::Tcp(accepting),
            Self::Exec(command) => Probe::Exec(command),
        })
    }

    pub(crate) fn fault(&self, port: Option<NonZero<u16>>) -> Option<&'static str> {
        match (self, port) {
            (Self::Http(Http { path, .. }), _) if parse_path(path.as_str()).is_none() => Some(Http::EXPECTED),
            (Self::Http(Http { port: None, .. }), None) => Some("needs a port for its HTTP probe. State one before the path as in `:8080/health`"),
            (Self::Grpc(Grpc { port: None, .. }), None) => Some("needs a port for its gRPC probe. State one in front, such as `:9090/`"),
            (Self::Http(_) | Self::Grpc(_) | Self::Tcp(_) | Self::Exec(_), _) => None,
        }
    }
}

impl<P> Probe<P>
where Self: JsonSchema
{
    fn beside<const COUNT: usize>(generator: &mut SchemaGenerator, description: &str, fields: [(&str, &str, Schema); COUNT]) -> Schema {
        let fields = fields.map(|(name, description, mut schema)| {
            schema.insert("description".to_owned(), description.into());
            (name.to_owned(), Value::from(schema))
        });
        let mut schema = Self::json_schema(generator);
        if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
            forms.iter_mut().filter_map(|form| form.get_mut("properties")?.as_object_mut()).for_each(|properties| properties.extend(fields.clone()));
        }
        schema.insert("description".to_owned(), description.into());
        schema
    }
}

impl From<&Probe<NonZero<u16>>> for Check {
    fn from(probe: &Probe<NonZero<u16>>) -> Self {
        match probe {
            Probe::Http(Http { port, path }) => Self::Http { port: *port, path: path.to_string() },
            Probe::Grpc(Grpc { port, service }) => Self::Grpc { port: *port, service: service.clone() },
            Probe::Tcp(port) => Self::Tcp(*port),
            Probe::Exec(command) => Self::Command(command.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, crate::Rewrite)]
#[schemars(description = "HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`.")]
#[schemars(with = "String", rename = "HttpProbe", extend("pattern" = format!(r"^(?::[1-9][0-9]*)?{}(?:\?[^\s#]*)?$", PATH)))]
pub struct Http<P = Option<NonZero<u16>>> {
    pub port: P,
    pub path: PathAndQuery,
}

impl Http {
    const EXPECTED: &str = "a path starting with one slash, such as `/health`, with an optional port before it, as in `:9100/health`";
}

impl FromStr for Http {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parsed = split_port(text).and_then(|(port, path)| Some(Self { port, path: parse_path(path)? }));
        parsed.ok_or_else(|| InvalidValue::withheld(Self::EXPECTED))
    }
}

impl<P> fmt::Display for Http<P>
where P: Copy + Into<Option<NonZero<u16>>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", prefixed(":", self.port.into()), self.path) }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, crate::Rewrite)]
#[schemars(
    description = "Service to ask about after a slash, such as `/orders.v1.Orders`, with an optional port in front, as in `:9090/orders.v1.Orders`. A slash alone asks about the whole server. \
    Without a slash, a server that has no health service passes too, once it answers."
)]
#[schemars(with = "String", rename = "GrpcProbe", extend("pattern" = "^(?::[1-9][0-9]*)?(?:/[A-Za-z0-9_.-]*)?$", "examples" = ["/orders.v1.Orders"]))]
pub struct Grpc<P = Option<NonZero<u16>>> {
    pub port: P,
    pub service: Option<String>,
}

impl FromStr for Grpc {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const EXPECTED: &str = "a slash with the name of a gRPC service, such as `/orders.v1.Orders`, with an optional port before it, as in `:9090/`";
        let is_name = |service: &str| service.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
        let parsed = split_port(text).map(|(port, rest)| (port, rest.strip_prefix('/'))).filter(|(_, service)| service.is_none_or(is_name));
        parsed.map(|(port, service)| Self { port, service: service.map(str::to_owned) }).ok_or_else(|| InvalidValue::withheld(EXPECTED))
    }
}

impl<P> fmt::Display for Grpc<P>
where P: Copy + Into<Option<NonZero<u16>>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", prefixed(":", self.port.into()), prefixed("/", self.service.as_deref())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split_port(text: &str) -> Option<(Option<NonZero<u16>>, &str)> {
    let (head, rest) = text.split_at(text.find('/').unwrap_or(text.len()));
    match head {
        "" => Some((None, rest)),
        _ => Some((Some(head.strip_prefix(':').filter(|digits| !digits.starts_with(['+', '0']))?.parse().ok()?), rest)),
    }
}
