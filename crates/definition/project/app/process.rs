use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use http::uri::PathAndQuery;
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::Schema;
use serde::Deserialize;
use serde_json::Value;
use serde_with::FromInto;
use zirbana_service_manager::supervision::{Check, Reload, Stop};

use crate::app::App;
use crate::app::api::Api;
use crate::decoding::entries;
use crate::errors::{Site, prefixed};
use crate::file::{FileContent, FilePath, MountPath, ProgramFile};
use crate::literal;
use crate::names::{Folder, Key, Name, PATH, VariableName, parse_path, parsed};
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Address, Id, Kind, ProcessReference, ProgramReference, Segment};
use crate::schedule::Schedule;
use crate::schema::{Annotation, record};
use crate::values::Expression;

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
    pub env: BTreeMap<VariableName, Expression> = BTreeMap::new(),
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

#[expect(clippy::module_name_repetitions, reason = "`Process` is the declaration alone, without its app and its name")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Deref)]
pub struct AppProcess<'app> {
    pub app: &'app App,
    pub name: &'app Name,
    #[deref(forward)]
    pub process: &'app Process,
}

impl AppProcess<'_> {
    pub fn address(self) -> Address { Address::from(&self.app.id).child(Segment::Process(self.name.clone())) }
    pub fn reference(self) -> ProcessReference { ProcessReference { app: self.app.id.clone(), process: self.name.clone() } }

    pub const fn serving_port(self) -> Option<NonZero<u16>> {
        match (self.process.run.is_task(), self.process.port) {
            (true, _) => None,
            (false, Some(port)) => Some(port),
            (false, None) => self.app.source.default_port(),
        }
    }

    pub(crate) fn site(self) -> Site { Site::from(&self.app.id).keys(&["processes", self.name.as_ref()]) }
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
#[schemars(description = "Readiness, liveness and shutdown settings for a process, container or daemon.")]
pub struct Lifecycle {
    #[schemars(description = "Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, and for a daemon, it is ready once it runs.")]
    pub ready: Option<Probe> = None,
    #[schemars(description = "Time to become ready after a start. Defaults to `1m`.")]
    pub start_timeout: Duration = Self::START_TIMEOUT,
    #[schemars(description = "Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. \
        Ask the program alone. A probe that asks a database restarts the program when the database is down, and belongs in `ready`. Local runs do not probe.")]
    pub live: Option<Live> = None,
    #[schemars(description = "How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.")]
    pub reload: Option<Reload> = None,
    #[schemars(description = "Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. \
        Defaults to the grace period of `stop`.")]
    pub drain: Option<Duration> = None,
    #[schemars(description = "Shutdown signal and grace period.")]
    pub stop: Stop<Duration>,
}

impl Lifecycle {
    pub const START_TIMEOUT: Duration = Duration::from_secs(const { NonZero::new(60).unwrap() });

    pub fn drains_within(&self) -> Duration { self.drain.unwrap_or(self.stop.within) }
}

impl fmt::Display for Lifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { ready, start_timeout, live, drain, stop: Stop { signal, within }, .. } = self;
        let (asked, live, drain) = (prefixed(" by ", ready.as_ref()), prefixed(", ", live.as_ref()), prefixed(", drain within ", *drain));
        write!(f, "ready{asked} within {start_timeout}{live}{drain}, stop within {within}{}", prefixed(", stop with ", *signal))
    }
}

// --- [PROBES]

#[record(derive_more::Display)]
#[schemars(rename = "Ready", description = "The program is ready once the probe passes.")]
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
    pub fn check(&self, port: Option<NonZero<u16>>) -> Result<Check, UnknownPort> {
        Ok(match self {
            Self::Http(Http { port: own, path }) => Check::Http { port: own.or(port).ok_or(UnknownPort)?, path: path.to_string() },
            Self::Grpc(Grpc { port: own, service }) => Check::Grpc { port: own.or(port).ok_or(UnknownPort)?, service: service.clone() },
            Self::Tcp(port) => Check::Tcp(*port),
            Self::Exec(command) => Check::Command(command.clone()),
        })
    }
}

#[record]
#[serde(try_from = "LiveOptions")]
#[schemars(!try_from, description = "The program is restarted once the probe has failed this many times in a row.", transform = spread)]
pub struct Live {
    #[serde(flatten)]
    pub probe: Probe,
    #[schemars(description = "Time between two probes. Defaults to `10s`.")]
    pub every: Duration = Duration::from_secs(const { NonZero::new(10).unwrap() }),
    #[schemars(description = "Time one probe has to pass. Defaults to `2s`.")]
    pub within: Duration = Duration::from_secs(const { NonZero::new(2).unwrap() }),
    #[schemars(description = "Failures in a row before the restart. Defaults to 3.")]
    pub failures: NonZero<u32> = const { NonZero::new(3).unwrap() },
}

impl TryFrom<LiveOptions> for Live {
    type Error = &'static str;

    fn try_from(LiveOptions { http, grpc, tcp, exec, every, within, failures }: LiveOptions) -> Result<Self, Self::Error> {
        let stated = [http.map(Probe::Http), grpc.map(Probe::Grpc), tcp.map(Probe::Tcp), exec.map(Probe::Exec)];
        let probe = stated.into_iter().flatten().exactly_one().map_err(|_| "expected one probe of `http`, `grpc`, `tcp` or `exec` beside its times, such as `{\"http\":\"/health\"}`")?;
        let usual = Self { probe, .. };
        Ok(Self { every: every.unwrap_or(usual.every), within: within.unwrap_or(usual.within), failures: failures.unwrap_or(usual.failures), ..usual })
    }
}

impl fmt::Display for Live {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { probe, every, within, failures } = self;
        write!(f, "restart after {failures} failures of {probe} every {every}, each within {within}")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveOptions {
    http: Option<Http>,
    grpc: Option<Grpc>,
    tcp: Option<NonZero<u16>>,
    exec: Option<NEVec<String>>,
    every: Option<Duration>,
    within: Option<Duration>,
    failures: Option<NonZero<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("needs a port to ask. State one in front, as in `:8080/health` for HTTP and `:9090/` for gRPC")]
pub struct UnknownPort;

#[parsed(withheld "a path starting with one slash, such as `/health`, with an optional port before it, as in `:9100/health`", derive_more::Display)]
#[display("{}{path}", prefixed(":", *port))]
#[schemars(description = "HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics?full=1`.")]
#[schemars(rename = "HttpProbe", extend("pattern" = format!(r"^(?::[1-9][0-9]*)?{}(?:\?[^\s#]*)?$", PATH)))]
pub struct Http {
    port: Option<NonZero<u16>>,
    path: PathAndQuery,
}

impl Http {
    fn read(text: &str) -> Option<Self> { split_port(text).and_then(|(port, path)| Some(Self { port, path: parse_path(path)? })) }
}

#[parsed(withheld "a slash with the name of a gRPC service, such as `/orders.v1.Orders`, with an optional port before it, as in `:9090/`", Default, derive_more::Display)]
#[display("{}{}", prefixed(":", *port), prefixed("/", service.as_deref()))]
#[schemars(description = "Service to ask about after a slash, with an optional port in front, such as `/orders.v1.Orders` or `:9090/orders.v1.Orders`. A slash alone asks about the whole server. \
    Without a slash, a server that has no health service passes too, once it answers.")]
#[schemars(rename = "GrpcProbe", extend("pattern" = "^(?::[1-9][0-9]*)?(?:/[A-Za-z0-9_.-]*)?$"))]
pub struct Grpc {
    port: Option<NonZero<u16>>,
    service: Option<String>,
}

impl Grpc {
    fn read(text: &str) -> Option<Self> {
        let is_name = |service: &str| service.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
        let (port, rest) = split_port(text)?;
        let service = rest.strip_prefix('/');
        service.is_none_or(is_name).then(|| Self { port, service: service.map(str::to_owned) })
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(super) static IMPLIED: LazyLock<(Name, Process)> = LazyLock::new(|| (literal!(Name, "web"), Process::default()));

// --- [OPERATIONS] ----------------------------------------------------------------------

fn spread(schema: &mut Schema) {
    let [fields, ..] = ["properties", "type", "unevaluatedProperties"].map(|keyword| schema.remove(keyword));
    let forms = schema.get_mut("oneOf").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut);
    forms.for_each(|form| {
        drop(form.insert("additionalProperties".to_owned(), false.into()));
        let own = form.get_mut("properties").and_then(Value::as_object_mut);
        own.into_iter().for_each(|own| own.extend(fields.iter().filter_map(Value::as_object).flatten().map(|(name, field)| (name.clone(), field.clone()))));
    });
}

fn split_port(text: &str) -> Option<(Option<NonZero<u16>>, &str)> {
    let (head, rest) = text.split_at(text.find('/').unwrap_or(text.len()));
    match head {
        "" => Some((None, rest)),
        _ => Some((Some(head.strip_prefix(':').filter(|digits| !digits.starts_with(['+', '0']))?.parse().ok()?), rest)),
    }
}
