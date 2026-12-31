use core::{fmt, iter, num::NonZero, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, sync::LazyLock};

use http::uri::PathAndQuery;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, DeserializeSeed, Error, IntoDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, forward_to_deserialize_any};
use serde_json::Value;
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeFromStr, FromInto, SerializeDisplay};
use strum::VariantNames;
use zirbana_service_manager::supervision::{Check, Reload, Stop};

use crate::app::api::Api;
use crate::decoding::{Peeked, entries, read};
use crate::errors::{InvalidValue, prefixed};
use crate::file::{FileContent, FilePath, MountPath, ProgramFile};
use crate::literal;
use crate::names::{Folder, Key, Name, PATH, parse_path};
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Address, Id, Kind, ProgramReference};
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
    #[serde(deserialize_with = "entries", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "Files for this process, by absolute path in its container. These replace app files at the same path.")]
    #[schemars(with = "BTreeMap<FilePath, FileContent>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<FileContent>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<FilePath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone.")]
    pub api: Option<Api> = None,
    #[schemars(description = "Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.")]
    #[schemars(with = "BTreeSet<ProgramReference>")]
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
    pub const fn is_task(&self) -> bool { !matches!(self, Self::Continuous) }

    pub const fn is_preparation(&self) -> bool { matches!(self, Self::Release | Self::Seed(_)) }

    pub const fn is_deferred(&self) -> bool { matches!(self, Self::Schedule(_) | Self::Manual) }
}

#[record(Default)]
#[schemars(description = "Readiness, liveness and shutdown settings for an application process or container.")]
pub struct Lifecycle {
    #[schemars(description = "Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.")]
    pub ready: Option<Probed<Ready>> = None,
    #[schemars(description = "Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. \
        Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe.")]
    pub live: Option<Probed<Live>> = None,
    #[schemars(description = "How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.")]
    pub reload: Option<Reload> = None,
    #[schemars(description = "Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. \
        Defaults to the grace period of `stop`.")]
    pub drain: Option<Duration> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop<Duration>,
}

impl Lifecycle {
    pub fn drains_within(&self) -> Duration { self.drain.unwrap_or(self.stop.within) }

    pub fn starts_within(&self) -> Duration { self.ready.as_ref().map_or(Ready::within(), |ready| ready.times.within) }
}

impl fmt::Display for Lifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { ready, live, drain, stop: Stop { signal, within }, .. } = self;
        let ready = ready.as_ref().map_or(Either::Left("ready by default"), Either::Right);
        write!(f, "{ready}{}{}{}, stop within {within}", prefixed(", ", live.as_ref()), prefixed(", drain within ", *drain), prefixed(", stop with ", *signal))
    }
}

// --- [PROBES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Rewrite)]
pub struct Probed<Times> {
    #[serde(flatten)]
    pub probe: Probe,
    #[serde(flatten)]
    pub times: Times,
}

#[record(Copy, Default)]
#[schemars(description = "The workload is ready once the probe answers.")]
pub struct Ready {
    #[schemars(description = "Time to become ready after a start. Defaults to `1m`.")]
    pub within: Duration = Ready::within(),
}

impl Ready {
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }
}

#[record(Copy, Default)]
#[schemars(description = "The workload is restarted once the probe has failed this many times in a row.")]
pub struct Live {
    #[schemars(description = "Time between two probes. Defaults to `10s`.")]
    pub every: Duration = Duration::from_secs(const { NonZero::new(10).unwrap() }),
    #[schemars(description = "Time one probe has to pass. Defaults to `2s`.")]
    pub within: Duration = Duration::from_secs(const { NonZero::new(2).unwrap() }),
    #[schemars(description = "Failures in a row before the restart. Defaults to 3.")]
    pub failures: NonZero<u32> = const { NonZero::new(3).unwrap() },
}

impl<Times: Default> From<Probe> for Probed<Times> {
    fn from(probe: Probe) -> Self { Self { probe, times: Times::default() } }
}

impl fmt::Display for Probed<Ready> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{} ready within {}", self.probe, self.times.within) }
}

impl fmt::Display for Probed<Live> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { probe, times: Live { every, within, failures } } = self;
        write!(f, "restart after {failures} failures of {probe} every {every}, each within {within}")
    }
}

impl<Times: DeserializeOwned> FromStr for Probed<Times> {
    type Err = serde_path_to_error::Error<serde_json::Error>;

    fn from_str(text: &str) -> Result<Self, Self::Err> { read(text.as_bytes()) }
}

impl<'de, Times: Deserialize<'de>> Deserialize<'de> for Probed<Times> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("an object with one probe")
            .map(|fields| {
                let mut stated = Stated { probe: None, times: &[], fields };
                let times = Times::deserialize(&mut stated)?;
                stated.probe.map(|probe| Self { probe, times }).ok_or_else(|| Error::custom(InvalidValue::withheld(Probe::EXPECTED)))
            })
            .deserialize(deserializer)
    }
}

impl<Times: JsonSchema> JsonSchema for Probed<Times> {
    fn schema_name() -> Cow<'static, str> { Times::schema_name() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (mut schema, times) = (Probe::json_schema(generator), Times::json_schema(generator));
        let fields = times.get("properties").and_then(Value::as_object);
        if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
            let forms = forms.iter_mut().filter_map(|form| form.get_mut("properties")?.as_object_mut());
            forms.for_each(|properties| properties.extend(fields.into_iter().flatten().map(|(name, field)| (name.clone(), field.clone()))));
        }
        schema.insert("description".to_owned(), times.get("description").cloned().unwrap_or_default());
        schema
    }
}

struct Stated<Fields> {
    probe: Option<Probe>,
    times: &'static [&'static str],
    fields: Fields,
}

impl<'de, Fields: MapAccess<'de>> Deserializer<'de> for &mut Stated<Fields> {
    type Error = Fields::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> { visitor.visit_map(self) }

    fn deserialize_struct<V: Visitor<'de>>(self, _: &'static str, times: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.times = times;
        visitor.visit_map(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier
        ignored_any
    }
}

impl<'de, Fields: MapAccess<'de>> MapAccess<'de> for Stated<Fields> {
    type Error = Fields::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        match self.fields.next_key::<String>()? {
            None => Ok(None),
            Some(key) if Probe::VARIANTS.contains(&key.as_str()) => {
                let probe = Probe::deserialize(MapAccessDeserializer::new(Peeked { first: Some(key), rest: &mut self.fields }))?;
                self.probe.replace(probe).map_or(Ok(()), |_| Err(Error::custom(InvalidValue::withheld(Probe::EXPECTED))))?;
                self.next_key_seed(seed)
            }
            Some(key) if self.times.contains(&key.as_str()) => seed.deserialize(key.into_deserializer()).map(Some),
            Some(key) => {
                let known = iter::chain(Probe::VARIANTS, self.times).format_with(", ", |word, write| write(&format_args!("`{word}`")));
                Err(Error::custom(format_args!("`{key}` is no field of a probe, which has {known}")))
            }
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> { self.fields.next_value_seed(seed) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display, strum::VariantNames, crate::Rewrite)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Probe {
    #[schemars(description = "Passes once an HTTP request answers.")]
    #[display("HTTP {_0}")]
    Http(Http),
    #[schemars(description = "Passes once the gRPC health service of the server answers `SERVING`.")]
    #[display("gRPC {_0}")]
    Grpc(Grpc),
    #[schemars(description = "Passes once a port accepts a connection.")]
    #[display("TCP {_0}")]
    Tcp(NonZero<u16>),
    #[schemars(description = "Passes once a command exits with success.")]
    #[display("exec [{}]", _0.iter().format(" "))]
    Exec(#[schemars(with = "Vec<String>", length(min = 1))] NEVec<String>),
}

impl Probe {
    const EXPECTED: &str = "one probe of `http`, `grpc`, `tcp` or `exec` beside its times, such as `{\"http\":\"/health\"}`";

    pub fn check(&self, port: Option<NonZero<u16>>) -> Result<Check, UnknownPort> {
        Ok(match self {
            Self::Http(Http { port: own, path }) => Check::Http { port: own.or(port).ok_or(UnknownPort)?, path: path.to_string() },
            Self::Grpc(Grpc { port: own, service }) => Check::Grpc { port: own.or(port).ok_or(UnknownPort)?, service: service.clone() },
            Self::Tcp(port) => Check::Tcp(*port),
            Self::Exec(command) => Check::Command(command.clone()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("needs a port to ask. State one in front, as in `:8080/health` for HTTP and `:9090/` for gRPC")]
pub struct UnknownPort;

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, crate::Rewrite)]
#[schemars(description = "HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics?full=1`.")]
#[schemars(with = "String", rename = "HttpProbe", extend("pattern" = format!(r"^(?::[1-9][0-9]*)?{}(?:\?[^\s#]*)?$", PATH)))]
pub struct Http {
    port: Option<NonZero<u16>>,
    path: PathAndQuery,
}

impl FromStr for Http {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const EXPECTED: &str = "a path starting with one slash, such as `/health`, with an optional port before it, as in `:9100/health`";
        let parsed = split_port(text).and_then(|(port, path)| Some(Self { port, path: parse_path(path)? }));
        parsed.ok_or_else(|| InvalidValue::withheld(EXPECTED))
    }
}

impl fmt::Display for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", prefixed(":", self.port), self.path) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, crate::Rewrite)]
#[schemars(description = "Service to ask about after a slash, with an optional port in front, such as `/orders.v1.Orders` or `:9090/orders.v1.Orders`. A slash alone asks about the whole server. \
    Without a slash, a server that has no health service passes too, once it answers.")]
#[schemars(with = "String", rename = "GrpcProbe", extend("pattern" = "^(?::[1-9][0-9]*)?(?:/[A-Za-z0-9_.-]*)?$"))]
pub struct Grpc {
    port: Option<NonZero<u16>>,
    service: Option<String>,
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

impl fmt::Display for Grpc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", prefixed(":", self.port), prefixed("/", self.service.as_deref())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split_port(text: &str) -> Option<(Option<NonZero<u16>>, &str)> {
    let (head, rest) = text.split_at(text.find('/').unwrap_or(text.len()));
    match head {
        "" => Some((None, rest)),
        _ => Some((Some(head.strip_prefix(':').filter(|digits| !digits.starts_with(['+', '0']))?.parse().ok()?), rest)),
    }
}
