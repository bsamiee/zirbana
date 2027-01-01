use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::FromInto;
use zirbana_service_manager::supervision::{Attempts, Limits, Logs, Restart, Scope, Start};

use crate::app::process::{Lifecycle, Trigger};
use crate::decoding::entries;
use crate::errors::InvalidValue;
use crate::file::{DaemonPath, FileContent, ProgramFile};
use crate::literal;
use crate::names::{Name, UserName, VariableName, text};
use crate::quantities::{Duration, Size};
use crate::reference::{Address, Id, Kind, ProgramReference, Segment};
use crate::schedule::Schedule;
use crate::schema::{builder, record, words};
use crate::values::Expression;
use crate::view::View;

// --- [VALUES] --------------------------------------------------------------------------

pub const MEMBER: &str = "member";
pub const ROUTER: &str = "router";

// --- [TYPES] ---------------------------------------------------------------------------

#[record(managed)]
#[schemars(description = "Native service managed by launchd on macOS or systemd on Linux.")]
#[schemars(rename = "Daemon", bound = "S: JsonSchema", transform = builder(&["id"]))]
#[serde(bound(deserialize = "S: Deserialize<'de>, O: Default"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<S = Option<Scope>, O = ()> {
    pub id: Id<{ Kind::Daemon }>,
    #[schemars(description = "Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.")]
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    #[schemars(description = "Executable to upload, by its path relative to the project. It gets the name the command starts with. Omit for a program already installed on the host.")]
    pub binary: Option<PathBuf> = None,
    #[schemars(description = "Service manager scope. Defaults to the user scope locally and system scope in named environments.")]
    pub scope: S,
    #[schemars(description = "Process environment. The default `PATH` is used unless overridden here.")]
    #[serde(deserialize_with = "entries", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<VariableName, Expression> = BTreeMap::new(),
    #[schemars(description = "Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.")]
    #[schemars(with = "BTreeMap<DaemonPath, FileContent>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<FileContent>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<DaemonPath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Working directory. Defaults to the engine directory for the service's scope.")]
    pub cwd: Option<WorkingDirectory> = None,
    #[schemars(description = "Username for a system service. Defaults to `root`.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "Resource limits for the daemon.")]
    pub limits: Limits<Size> = Limits { .. },
    #[schemars(description = "Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.")]
    #[schemars(with = "BTreeSet<ProgramReference>")]
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub after: BTreeSet<Address> = BTreeSet::new(),
    #[schemars(description = "File limits for launchd on macOS. Omit on Linux, where the journal controls retention.")]
    pub logs: Option<Logs<Size>> = None,
    #[schemars(description = "When it starts. Defaults to `automatic`, which is at login for user daemons and at boot for system daemons.")]
    pub start: Start = Start::Automatic,
    #[schemars(description = "Restart policy after exit. Daemons restart after failure by default.")]
    pub restart: Option<Restart> = None,
    #[schemars(description = "Maximum number of start attempts. Unlimited by default.")]
    pub attempts: Attempts = Attempts::Unlimited,
    #[schemars(description = "What the daemon tells systemd with `sd_notify`, in place of a probe in `keep.ready`.")]
    pub notify: Option<Notify> = None,
    #[schemars(description = "Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence.")]
    pub watchdog: Option<Duration> = None,
    #[schemars(description = "Readiness, liveness and shutdown settings.")]
    #[serde(default)]
    pub keep: Lifecycle,
    #[schemars(description = "Run the command to completion on a calendar instead of running as a continuous service.")]
    pub schedule: Option<Schedule> = None,
    #[schemars(description = "Time a scheduled command may run before it is stopped.")]
    pub timeout: Option<Duration> = None,
    #[serde(skip)]
    pub on: O,
}

impl<S, O> Daemon<S, O> {
    pub fn trigger(&self) -> Trigger { self.schedule.clone().map_or(Trigger::Continuous, Trigger::Schedule) }
    pub fn restart(&self) -> Restart { self.restart.unwrap_or(if self.schedule.is_some() { Restart::Never } else { Restart::OnFailure }) }
}

impl Daemon {
    pub(crate) fn scope_in(&self, view: &View<'_>) -> Scope { self.scope.unwrap_or(if view.environment.is_local() { Scope::User } else { Scope::System }) }
}

#[words]
#[schemars(description = "Which messages of a daemon systemd waits for.")]
pub enum Notify {
    #[schemars(description = "`READY=1` once the daemon has started.")]
    Ready,
    #[schemars(description = "`READY=1` once it has started, and again after each reload, which systemd asks for with a signal.")]
    Reload,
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

impl TryFrom<&Name> for HostDuty {
    type Error = strum::ParseError;

    fn try_from(value: &Name) -> Result<Self, Self::Error> { AsRef::<str>::as_ref(value).parse() }
}

impl From<HostDuty> for Segment {
    fn from(value: HostDuty) -> Self { Self::Daemon(literal!(Name, value.into_str())) }
}

// --- [EXECUTABLES]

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
        Ok(Self { program: program.parse()?, arguments: arguments.collect() })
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

impl Program {
    pub fn bare(&self) -> Option<&str> { (!self.as_ref().starts_with('/')).then_some(self.as_ref()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_path(text: &str) -> bool { text.starts_with('/') && text.len() <= 1023 && text.split('/').all(|name| name.len() <= 255) }
