use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Either;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::SetPreventDuplicates;
use zirbana_service_manager::supervision::{Attempts, Limits, Logs, Restart, Scope, Start, Stop};

use crate::app::process::{Http, Probe, Ready};
use crate::decoding::variables;
use crate::errors::{InvalidValue, Refusal, Site, Subject, prefixed};
use crate::names::{UserName, VariableName, text};
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record};

// --- [VALUES] --------------------------------------------------------------------------

pub const BACKUP: &str = "backup";

pub const OUTBOX_RELAY: &str = "outbox-relay";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DAEMONS]

#[record]
#[schemars(description = "Native service managed by launchd on macOS or systemd on Linux.")]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default", transform = builder(&["id"]))]
#[serde(bound(deserialize = "K: Deserialize<'de> + Default, S: Deserialize<'de> + Default, O: Default"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<K = Supervision, S = Option<Scope>, O = ()> {
    pub id: Id<{ Kind::Daemon }>,
    #[schemars(description = "Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.")]
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    #[schemars(description = "Executable source. Defaults to a program already installed on the host.")]
    #[serde(default)]
    pub binary: Binary = Binary::Present,
    #[schemars(description = "Service manager scope. Defaults to the user scope locally and system scope in named environments.")]
    #[serde(default)]
    pub scope: S,
    #[schemars(description = "Process environment. The default `PATH` is used unless overridden here.")]
    #[serde(default, deserialize_with = "variables")]
    pub env: BTreeMap<VariableName, String> = BTreeMap::new(),
    #[schemars(description = "Working directory. Defaults to the engine directory for the service's scope.")]
    pub cwd: Option<WorkingDirectory> = None,
    #[schemars(description = "Username for a system service. Defaults to `root`.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "Resource limits for the daemon.")]
    #[serde(default)]
    pub limits: Limits<Size> = Limits { .. },
    #[schemars(description = "Daemons that must start before this one.")]
    #[serde_as(as = "SetPreventDuplicates<_>")]
    #[serde(default)]
    pub after: BTreeSet<Id<{ Kind::Daemon }>> = BTreeSet::new(),
    #[schemars(description = "File limits for launchd on macOS. Omit on Linux, where the journal controls retention.")]
    pub logs: Option<Logs<Size>> = None,
    #[schemars(description = "Startup, restart, readiness, and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(description = "Assigned machine, populated by the placement plan.")]
    #[serde(skip_deserializing, skip_serializing_if = "crate::container::is_undeclared")]
    #[schemars(skip)]
    pub on: O,
}

impl Daemon {
    #[must_use]
    pub fn new(id: Id<{ Kind::Daemon }>, command: CommandLine) -> Self { Self { id, command, scope: None, keep: Supervision::default(), on: (), .. } }

    #[must_use]
    pub fn supervision(&self, scope: Scope) -> Supervision<Start, Restart> {
        let start = match scope {
            Scope::User => Start::Login,
            Scope::System => Start::Boot,
        };
        Supervision { start: self.keep.start.unwrap_or(start), restart: self.keep.restart.unwrap_or(Restart::OnFailure), ..self.keep.clone() }
    }

    pub(crate) fn scope_at(&self, at: &Site) -> Scope {
        self.scope.unwrap_or(match at.subject {
            Subject::Local => Scope::User,
            Subject::Backend | Subject::Declared(_) => Scope::System,
        })
    }

    pub(crate) fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let refuse = |field: Site, reason: &str| field.refuse(format!("`{}` {reason}", self.id));
        let scope = self.scope_at(at);
        let started = match (scope, self.keep.start) {
            (Scope::User, Some(Start::Boot)) => Some("starts at `boot`, where the `user` scope starts at `login`. State `scope` as `system`, or omit `start`"),
            (Scope::System, Some(Start::Login)) => Some("starts at `login`, where the `system` scope starts at `boot`. State `scope` as `user`, or omit `start`"),
            (Scope::User, None | Some(Start::Login | Start::Manual)) | (Scope::System, None | Some(Start::Boot | Start::Manual)) => None,
        };
        let owned = scope == Scope::User && self.user.is_some();
        let unported = matches!(self.keep.ready, Some(Ready::Probe { probe: Probe::Http(Http { port: None, .. }), .. }));
        let (rooted, nameless) = match &self.binary {
            Binary::Present => (false, false),
            Binary::File(file) => (self.command.program.bare().is_none(), file.file_name().is_none()),
        };
        let faults = [
            rooted.then(|| refuse(at.key("command").index(0), "uploads its `binary` under the name its command starts with. State a name in place of a path, or omit `binary`")),
            nameless.then(|| refuse(at.keys(&["binary", "file"]), "uploads its `binary` from a path that names no file")),
            owned.then(|| refuse(at.key("user"), "runs as the user who signs in. State `scope` as `system`, or omit `user`")),
            started.map(|reason| refuse(at.keys(&["keep", "start"]), reason)),
            unported.then(|| refuse(at.keys(&["keep", "ready"]), "has no `port` for its HTTP probe to ask. State one before the path, as in `:9100/metrics`")),
        ];
        faults.into_iter().flatten()
    }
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
    pub stop: Stop<Duration>,
}

impl<P> fmt::Display for Supervision<Start, Restart, P>
where Ready<P>: fmt::Display
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { start, restart, attempts, ready, stop: Stop { signal, within } } = self;
        let limit = if let Attempts::Count(count) = attempts { Some(format!("{count} starts")) } else { None };
        let ready = ready.as_ref().map_or(Either::Left("ready when started"), Either::Right);
        write!(f, "start {start}, restart {restart}{}, {ready}{}, stop within {within}", prefixed(" with at most ", limit), prefixed(", stop with ", *signal))
    }
}

// --- [EXECUTABLES]

#[record(Default)]
#[schemars(description = "Source of the daemon executable.")]
pub enum Binary {
    #[schemars(description = "Use an executable already installed on the host.")]
    #[default]
    Present,
    #[schemars(description = "Upload an executable from a path relative to the project. It gets the name the daemon's command starts with.", transform = builder(&["file"]))]
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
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

impl Program {
    #[must_use]
    pub fn bare(&self) -> Option<&str> { (!self.as_ref().starts_with('/')).then_some(self.as_ref()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_path(text: &str) -> bool { text.starts_with('/') && text.len() <= 1023 && text.split('/').all(|name| name.len() <= 255) }
