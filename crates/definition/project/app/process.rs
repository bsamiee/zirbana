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

use crate::decoding::{read, variables};
use crate::errors::{InvalidValue, Refusal, Site, prefixed};
use crate::file::{ContentOrFile, FilePath, ProgramFile};
use crate::literal;
use crate::names::{Folder, Key, Name};
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Address, Id, Kind};
use crate::schedule::Schedule;
use crate::schema::{Annotation, record};
use crate::values::ProgramEnvironment;
use crate::volume::MountPath;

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
    #[schemars(description = "Readiness criteria and shutdown behavior.")]
    pub keep: Lifecycle,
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
#[schemars(description = "Readiness and shutdown settings for an application process or container.", rename = "Lifecycle", bound = "Ready<P>: JsonSchema")]
#[serde(default)]
#[serde(bound(deserialize = "Lifecycle<P>: Default, Ready<P>: Deserialize<'de>", serialize = "Ready<P>: Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Lifecycle<P = Option<NonZero<u16>>> {
    #[schemars(description = "Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.")]
    pub ready: Option<Ready<P>> = None,
    #[schemars(description = "How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.")]
    pub reload: Option<Reload> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop<Duration>,
}

impl<P> Default for Lifecycle<P> {
    fn default() -> Self { Self { stop: Stop::default(), .. } }
}

impl Lifecycle {
    #[must_use]
    pub fn at(self, port: Option<NonZero<u16>>) -> Lifecycle<NonZero<u16>> { Lifecycle { ready: self.ready.and_then(|ready| ready.at(port)), reload: self.reload, stop: self.stop } }

    pub(crate) fn faults(&self, at: &Site, task: bool, port: Option<NonZero<u16>>, timeout: Option<Duration>) -> impl Iterator<Item = Refusal> + use<> {
        let ready = match (&self.ready, task) {
            (None, _) => None,
            (Some(_), true) => Some("a task runs to completion and has no readiness probe"),
            (Some(ready), false) => ready.unanswered(port),
        };
        at.faults([
            (&["port"], (task && port.is_some()).then(|| "a task listens on no port".to_owned())),
            (&["timeout"], (!task && timeout.is_some()).then(|| "only a task ends. State `run`, or drop the time limit".to_owned())),
            (&["keep", "ready"], ready.map(str::to_owned)),
            (&["keep", "reload"], (task && self.reload.is_some()).then(|| "a task runs once and has nothing to reload".to_owned())),
        ])
    }
}

impl<P> fmt::Display for Lifecycle<P>
where Ready<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { ready, stop: Stop { signal, within }, .. } = self;
        let ready = ready.as_ref().map_or(Either::Left("ready by default"), Either::Right);
        write!(f, "{ready}{}, stop within {within}", prefixed(", stop with ", *signal))
    }
}

// --- [READINESS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    pub fn at(self, port: Option<NonZero<u16>>) -> Option<Ready<NonZero<u16>>> {
        let probe = match self.probe {
            Probe::Http(Http { port: stated, path }) => Probe::Http(Http { port: stated.or(port)?, path }),
            Probe::Tcp(accepting) => Probe::Tcp(accepting),
            Probe::Exec(command) => Probe::Exec(command),
        };
        Some(Ready { probe, within: self.within })
    }

    pub(crate) fn unanswered(&self, port: Option<NonZero<u16>>) -> Option<&'static str> {
        match (&self.probe, port) {
            (Probe::Http(Http { path, .. }), _) if !Http::is_target(path.as_str()) => Some(Http::EXPECTED),
            (Probe::Http(Http { port: None, .. }), None) => Some("needs a port for HTTP readiness. State one before the path as in `:8080/health`"),
            _ => None,
        }
    }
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
        const EXPECTED: &str = "one probe of `http`, `tcp` or `exec` beside an optional `within`, such as `{\"http\":\"/health\"}`";
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Stated {
            http: Option<Http>,
            tcp: Option<NonZero<u16>>,
            exec: Option<NEVec<String>>,
            #[serde(default = "Ready::within")]
            within: Duration,
        }
        let Stated { http, tcp, exec, within } = Stated::deserialize(deserializer)?;
        let probe = [http.map(Probe::Http), tcp.map(Probe::Tcp), exec.map(Probe::Exec)].into_iter().flatten().exactly_one();
        probe.map(|probe| Self { probe, within }).map_err(|_| Error::custom(InvalidValue::withheld(EXPECTED)))
    }
}

impl<P> JsonSchema for Ready<P>
where Probe<P>: JsonSchema
{
    fn schema_name() -> Cow<'static, str> { "Ready".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = Probe::<P>::json_schema(generator);
        let within = Value::from(generator.subschema_for::<Duration>());
        if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
            forms.iter_mut().filter_map(|form| form.get_mut("properties")?.as_object_mut()).for_each(|fields| {
                fields.insert("within".to_owned(), within.clone());
            });
        }
        schema.insert("description".to_owned(), "The workload is ready once the probe answers.".into());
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

impl From<&Probe<NonZero<u16>>> for Check {
    fn from(probe: &Probe<NonZero<u16>>) -> Self {
        match probe {
            Probe::Http(Http { port, path }) => Self::Http { port: *port, path: path.to_string() },
            Probe::Tcp(port) => Self::Tcp(*port),
            Probe::Exec(command) => Self::Command(command.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema)]
#[schemars(description = "HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`.")]
#[schemars(with = "String", rename = "HttpProbe", extend("pattern" = format!(r"^(?::[1-9][0-9]*)?{}(?:\?[^\s#]*)?$", Http::PATH)))]
pub struct Http<P = Option<NonZero<u16>>> {
    pub port: P,
    pub path: PathAndQuery,
}

impl Http {
    const EXPECTED: &str = "a path starting with one slash, such as `/health`, with an optional port before it, as in `:9100/health`";
    pub(crate) const PATH: &str = r"/(?:[^/?#\x00-\x20\x7f][^?#\x00-\x20\x7f]*)?";

    fn is_target(text: &str) -> bool { text.strip_prefix('/').is_some_and(|rest| !rest.starts_with('/') && !rest.contains(char::is_whitespace)) }

    pub(crate) fn parse_path(text: &str) -> Option<PathAndQuery> { text.parse::<PathAndQuery>().ok().filter(|path| path.as_str() == text && Self::is_target(text)) }
}

impl FromStr for Http {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parsed = || {
            let (head, path) = text.split_at(text.find('/')?);
            let port = match head {
                "" => None,
                _ => Some(head.strip_prefix(':').filter(|digits| !digits.starts_with(['+', '0']))?.parse().ok()?),
            };
            Some(Self { port, path: Self::parse_path(path)? })
        };
        parsed().ok_or_else(|| InvalidValue::withheld(Self::EXPECTED))
    }
}

impl<P> fmt::Display for Http<P>
where P: Copy + Into<Option<NonZero<u16>>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}{}", prefixed(":", self.port.into()), self.path) }
}
