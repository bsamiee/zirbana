use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Either;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{FromInto, SetPreventDuplicates};
use zirbana_service_manager::supervision::{Attempts, Limits, Logs, OnChange, Restart, Scope, ServiceReload, Start, Stop};

use crate::app::process::{Liveness, Ready};
use crate::decoding::variables;
use crate::errors::{InvalidValue, Refusal, Site, Subject, prefixed};
use crate::file::{ContentOrFile, DaemonPath, ProgramFile};
use crate::literal;
use crate::names::{Name, UserName, text};
use crate::program::Assignment;
use crate::quantities::{Duration, Size};
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use crate::schedule::Schedule;
use crate::schema::{Annotation, builder, record, words};
use crate::values::ProgramEnvironment;

// --- [VALUES] --------------------------------------------------------------------------

pub const MEMBER: &str = "member";

pub const ROUTER: &str = "router";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DAEMONS]

#[record]
#[schemars(description = "Native service managed by launchd on macOS or systemd on Linux.")]
#[schemars(rename = "Daemon", bound = "K: JsonSchema, S: JsonSchema, O: JsonSchema", transform = builder(&["id"]))]
#[serde(bound(deserialize = "K: Deserialize<'de> + Default, S: Deserialize<'de> + Default, O: Default"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<K = Supervision, S = Option<Scope>, O = ()> {
    pub id: Id<{ Kind::Daemon }>,
    #[schemars(description = "Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.")]
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    #[schemars(description = "Executable source. Defaults to a program already installed on the host.")]
    pub binary: Binary = Binary::Present,
    #[schemars(!default, description = "Service manager scope. Defaults to the user scope locally and system scope in named environments.")]
    #[serde(default)]
    pub scope: S,
    #[schemars(description = "Process environment. The default `PATH` is used unless overridden here.")]
    #[serde(deserialize_with = "variables")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.")]
    #[schemars(with = "BTreeMap<DaemonPath, ContentOrFile>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<ContentOrFile>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<DaemonPath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Working directory. Defaults to the engine directory for the service's scope.")]
    pub cwd: Option<WorkingDirectory> = None,
    #[schemars(description = "Username for a system service. Defaults to `root`.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "Resource limits for the daemon.")]
    pub limits: Limits<Size> = Limits { .. },
    #[schemars(description = "Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.")]
    #[schemars(transform = Annotation::Reference(vec!["process", "container", "daemon"]))]
    #[serde_as(as = "SetPreventDuplicates<_>")]
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub after: BTreeSet<Address> = BTreeSet::new(),
    #[schemars(description = "File limits for launchd on macOS. Omit on Linux, where the journal controls retention.")]
    pub logs: Option<Logs<Size>> = None,
    #[schemars(default = "<Supervision>::default", description = "Startup, restart, readiness, liveness and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Run the command to completion on a calendar instead of running as a continuous service.")]
    pub schedule: Option<Schedule> = None,
    #[schemars(description = "Time a scheduled command may run before it is stopped.")]
    pub timeout: Option<Duration> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(default = "<()>::default", description = "Assigned machine, populated by the placement plan.")]
    #[serde(skip_deserializing, skip_serializing_if = "crate::decoding::is_undeclared")]
    pub on: O,
}

impl Daemon {
    #[must_use]
    pub fn new(id: Id<{ Kind::Daemon }>, command: CommandLine) -> Self { Self { id, command, scope: None, keep: Supervision::default(), on: (), .. } }

    pub(crate) fn assignments(&self, at: &Site) -> impl Iterator<Item = Assignment<'_>> + use<'_> { Assignment::all(at, &self.env, &self.files) }

    #[must_use]
    pub fn supervision(&self, scope: Scope) -> Supervision<Start, Restart, NonZero<u16>> {
        let (start, restart) = match self.schedule {
            Some(_) => (Start::Manual, Restart::Never),
            None => (
                self.keep.start.unwrap_or(match scope {
                    Scope::User => Start::Login,
                    Scope::System => Start::Boot,
                }),
                self.keep.restart.unwrap_or(Restart::OnFailure),
            ),
        };
        let keep = self.keep.clone();
        let ready = keep.ready.and_then(|ready| match ready {
            Readiness::Notify => Some(Readiness::Notify),
            Readiness::Probe(ready) => ready.at(None).map(Readiness::Probe),
        });
        Supervision { start, restart, ready, live: keep.live.and_then(|live| live.at(None)), ..keep }
    }

    pub(crate) fn scope_at(&self, at: &Site) -> Scope {
        self.scope.unwrap_or(match at.subject {
            Subject::Local => Scope::User,
            Subject::Backend | Subject::Declared(_) => Scope::System,
        })
    }

    pub(crate) fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        const REREAD: &str = "reads its files at each scheduled time and has nothing to reload";
        let refuse = |field: Site, reason: &str| field.refuse(format!("`{}` {reason}", self.id));
        let scope = self.scope_at(at);
        let scheduled = self.schedule.is_some();
        let started = match (self.keep.start, scheduled, scope) {
            (Some(Start::Boot | Start::Login), true, _) => Some("starts at each scheduled time"),
            (Some(Start::Boot), false, Scope::User) => Some("needs system scope to start at boot"),
            (Some(Start::Login), false, Scope::System) => Some("needs user scope to start at login"),
            _ => None,
        };
        let owned = scope == Scope::User && self.user.is_some();
        let readiness = match (&self.schedule, &self.keep.ready) {
            (Some(_), Some(_)) => Some("runs on a schedule and takes no readiness probe"),
            (None, Some(Readiness::Probe(ready))) => ready.probe.fault(None),
            (_, None) | (None, Some(Readiness::Notify)) => None,
        };
        let liveness = match (&self.keep.live, self.keep.restart, &at.subject) {
            (Some(_), ..) if scheduled => Some("runs on a schedule and takes no liveness probe"),
            (Some(_), Some(Restart::Never), _) => Some("stays down after a hang. State `restart` as `on-failure` or `always`, or omit `live`"),
            (Some(Liveness::Probe(_)), _, Subject::Backend | Subject::Declared(_)) if scope == Scope::User =>
                Some("needs system scope, as its machine probes and restarts services of the system alone. State `notify` in place of a probe to stay in user scope"),
            (Some(Liveness::Probe(live)), ..) => live.probe.fault(None),
            (None | Some(Liveness::Notify(_)), ..) => None,
        };
        let reload = match (&self.keep.reload, &self.keep.ready) {
            (Some(_), _) if scheduled => Some(REREAD),
            (Some(ServiceReload::Notify), None | Some(Readiness::Probe(_))) =>
                Some("tells systemd of the end of a reload, and systemd waits for the same message at its start. State `ready` as `notify` too"),
            (None | Some(ServiceReload::Program(_)), _) | (Some(ServiceReload::Notify), Some(Readiness::Notify)) => None,
        };
        let (rooted, nameless) = match &self.binary {
            Binary::Present => (false, false),
            Binary::File(file) => (self.command.program.bare().is_none(), file.file_name().is_none()),
        };
        let duty = HostDuty::try_from(self.id.name()).ok().filter(|duty| at.subject != Subject::Local || *duty == HostDuty::Workloads);
        let faults = [
            duty.map(|duty| at.key("id").refuse(format!("the engine installs a `{}` of its own to {}. Choose another name", self.id, duty.purpose()))),
            rooted.then(|| refuse(at.key("command").index(0), "uploads its `binary` under the name its command starts with. State a name in place of a path, or omit `binary`")),
            nameless.then(|| refuse(at.keys(&["binary", "file"]), "uploads its `binary` from a path that names no file")),
            owned.then(|| refuse(at.key("user"), "runs as the user who signs in. State `scope` as `system`, or omit `user`")),
            started.map(|reason| refuse(at.keys(&["keep", "start"]), reason)),
            readiness.map(|reason| refuse(at.keys(&["keep", "ready"]), reason)),
            liveness.map(|reason| refuse(at.keys(&["keep", "live"]), reason)),
            (!scheduled && self.timeout.is_some()).then(|| refuse(at.key("timeout"), "needs a schedule to limit the length of one run")),
            (scheduled && self.keep.restart.is_some_and(|restart| restart != Restart::Never))
                .then(|| refuse(at.keys(&["keep", "restart"]), "starts at each scheduled time and cannot restart on exit")),
            (scheduled && self.keep.attempts != Attempts::Unlimited).then(|| refuse(at.keys(&["keep", "attempts"]), "runs once per scheduled time")),
            reload.map(|reason| refuse(at.keys(&["keep", "reload"]), reason)),
        ];
        let files = self.files.iter().flat_map(|(path, file)| {
            let at = at.keys(&["files", path.as_ref()]);
            let unread = (scheduled && file.change != OnChange::Restart).then(|| refuse(at.key("change"), REREAD));
            let misplaced = match scope {
                Scope::User => file.owner.as_ref().map(|_| refuse(at.key("owner"), "runs as the user who signs in, and its files belong to them. State `scope` as `system`, or omit `owner`")),
                Scope::System => AsRef::<str>::as_ref(path).starts_with('~').then(|| refuse(at, "has no home folder in system scope. State a path from `/`")),
            };
            iter::chain(unread, misplaced)
        });
        let files = files.chain(crate::file::check(self.assignments(at), &BTreeMap::new())).collect::<Vec<_>>();
        faults.into_iter().flatten().chain(files)
    }
}

// --- [SUPERVISION]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display, crate::Rewrite)]
#[serde(rename_all = "lowercase", bound(serialize = "Ready<P>: Serialize"))]
#[schemars(rename = "Readiness", bound = "Ready<P>: JsonSchema")]
pub enum Readiness<P = Option<NonZero<u16>>> {
    #[schemars(description = "The daemon notifies systemd when it is ready.")]
    #[display("ready after notification")]
    Notify,
    #[serde(untagged)]
    Probe(Ready<P>),
}

impl<'de, P> Deserialize<'de> for Readiness<P>
where Ready<P>: Deserialize<'de>
{
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("`notify` or one readiness probe")
            .string(|word| (word == "notify").then_some(Self::Notify).ok_or_else(|| Error::unknown_variant(word, &["notify"])))
            .map(|probe| probe.deserialize().map(Self::Probe))
            .deserialize(deserializer)
    }
}

#[record(Default)]
#[schemars(description = "Startup, restart, readiness, liveness and shutdown settings for a daemon.", rename = "Supervision")]
#[schemars(!default, bound = "S: JsonSchema, R: JsonSchema, Ready<P>: JsonSchema, Liveness<P>: JsonSchema")]
#[serde(bound(
    deserialize = "S: Deserialize<'de>, R: Deserialize<'de>, Supervision<S, R, P>: Default, Ready<P>: Deserialize<'de>, Liveness<P>: Deserialize<'de>",
    serialize = "S: Serialize, R: Serialize, Ready<P>: Serialize, Liveness<P>: Serialize"
))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Supervision<S = Option<Start>, R = Option<Restart>, P = Option<NonZero<u16>>> {
    #[schemars(description = "Start automatically at login for user daemons and at boot for system daemons.")]
    pub start: S,
    #[schemars(description = "Restart policy after exit. Daemons restart after failure by default.")]
    pub restart: R,
    #[schemars(default, description = "Maximum number of start attempts. Unlimited by default.")]
    pub attempts: Attempts = Attempts::Unlimited,
    #[schemars(description = "Readiness probe. A daemon is ready at startup by default.")]
    pub ready: Option<Readiness<P>> = None,
    #[schemars(description = "How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. \
        Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe.")]
    pub live: Option<Liveness<P>> = None,
    #[schemars(description = "How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well.")]
    pub reload: Option<ServiceReload> = None,
    #[schemars(default, description = "Shutdown signal and grace period.")]
    pub stop: Stop<Duration>,
}

impl<P> fmt::Display for Supervision<Start, Restart, P>
where
    Readiness<P>: fmt::Display,
    Liveness<P>: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { start, restart, attempts, ready, live, stop: Stop { signal, within }, .. } = self;
        let limit = if let Attempts::Count(count) = attempts { Some(format!("{count} starts")) } else { None };
        let ready = ready.as_ref().map_or(Either::Left("ready when started"), Either::Right);
        let (limit, live, signal) = (prefixed(" with at most ", limit), prefixed(", ", live.as_ref()), prefixed(", stop with ", *signal));
        write!(f, "start {start}, restart {restart}{limit}, {ready}{live}{signal}, stop within {within}")
    }
}

// --- [DUTIES]

#[words(strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case", const_into_str)]
pub enum HostDuty {
    Backup,
    BackupPrune,
    BackupSanitized,
    BaseBackup,
    Monitor,
    OutboxRelay,
    Supervisor,
    Workloads,
}

impl HostDuty {
    pub(crate) const fn purpose(self) -> &'static str {
        match self {
            Self::Backup => "archive durable data",
            Self::BackupPrune => "expire archives",
            Self::BackupSanitized => "sanitize archives",
            Self::BaseBackup => "take base backups of PostgreSQL servers",
            Self::Monitor => "collect observations and deliver alerts",
            Self::OutboxRelay => "deliver PostgreSQL messages",
            Self::Supervisor => "restart programs that hang",
            Self::Workloads => "run scheduled and on-demand commands",
        }
    }
}

impl TryFrom<&Name> for HostDuty {
    type Error = strum::ParseError;

    fn try_from(value: &Name) -> Result<Self, Self::Error> { AsRef::<str>::as_ref(value).parse() }
}

impl From<HostDuty> for Segment {
    fn from(value: HostDuty) -> Self { Self::Daemon(literal!(Name, value.into_str())) }
}

// --- [EXECUTABLES]

#[record]
#[schemars(description = "Source of the daemon executable.")]
pub enum Binary {
    #[schemars(description = "Use an executable already installed on the host.")]
    Present,
    #[schemars(description = "Upload an executable from a path relative to the project. It gets the name the daemon's command starts with.", transform = builder(&["file"]))]
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, crate::Rewrite)]
#[serde(try_from = "NEVec<String>", into = "NEVec<String>")]
pub struct CommandLine {
    pub program: Program,
    pub arguments: Vec<String> = Vec::new(),
}

impl TryFrom<NEVec<String>> for CommandLine {
    type Error = InvalidValue;

    fn try_from(value: NEVec<String>) -> Result<Self, Self::Error> {
        let (program, arguments) = value.into_nonempty_iter().next();
        Ok(Self { program: Program::try_new(program)?, arguments: arguments.collect() })
    }
}

impl From<CommandLine> for NEVec<String> {
    fn from(CommandLine { program, arguments }: CommandLine) -> Self { Self::from((program.to_string(), arguments)) }
}

text! {
    Program(withheld "a program: a name such as `nginx`, with none of `-@:|+!` first, or the path of a file from `/`, holding no quote, `\\`, `*`, `?` or `[`", r#"[^\x00-\x1F\x7F"'\\*?\[]+"#)
        where |program: &str| match program.rsplit_once('/') {
            Some((_, name)) => is_path(program) && !matches!(name, "" | "." | ".."),
            None => program.len() <= 255 && !program.starts_with(['-', '@', ':', '|', '+', '!']) && !matches!(program, "." | ".." | ";"),
        };
    WorkingDirectory(named "a folder such as `/srv/shop`: a path from `/` with no `..`, no line break, and no space or `\\` at its end", r"[^\x00-\x1F\x7F]+")
        where |path: &str| is_path(path) && !path.ends_with([' ', '\\']) && !path.split('/').any(|name| name == "..");
}

crate::Rewrite! { Program, WorkingDirectory }

impl Program {
    #[must_use]
    pub fn bare(&self) -> Option<&str> { (!self.as_ref().starts_with('/')).then_some(self.as_ref()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_path(text: &str) -> bool { text.starts_with('/') && text.len() <= 1023 && text.split('/').all(|name| name.len() <= 255) }
