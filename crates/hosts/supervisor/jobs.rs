use core::iter;
use core::num::NonZero;
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;
use futures::{StreamExt, future, stream};
use validated::Validated;
use zirbana_document::host::SYSTEM;
use zirbana_ssh::connection::Connection;

use crate::endpoint::{digested, named, os};
use crate::probe::wait;
use zirbana_document::error::{By, Field, Refusal, Rule, Subject, grouped};
use zirbana_document::host::{Os, Scope, Supervisor};
use zirbana_document::local::{Binary, CommandLine, Daemon, Logs, Program};
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Ready, Restart, Start};
use zirbana_plan::folder::{EngineHome, OWN, Own, Subfolder, kept};

use crate::endpoint::Endpoint;
use crate::error::SupervisorError;
use crate::{launchd, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
pub enum Kind {
    #[strum(serialize = "plist")]
    List,
    #[strum(serialize = "service")]
    Service,
    #[strum(serialize = "timer")]
    Timer,
    #[strum(serialize = "env")]
    Environment,
}

impl Kind {
    #[must_use]
    pub(crate) fn of(path: &Path) -> Option<Self> {
        match path.extension().and_then(OsStr::to_str).map(str::parse::<Self>) {
            Some(Ok(kind)) => Some(kind),
            Some(Err(strum::ParseError::VariantNotFound)) | None => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unloaded,
    Loaded,
}

impl From<Status> for State {
    fn from(value: Status) -> Self {
        match value {
            Status::Unloaded => Self::Unloaded,
            Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => Self::Loaded,
        }
    }
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct JobKey {
    pub name: String,
    pub scope: Scope,
}

impl JobKey {
    pub const fn new(name: String, scope: Scope) -> Self { Self { name, scope } }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub job: JobKey,
    pub act: Act,
    pub upload: Option<(PathBuf, PathBuf)>,
    pub ready: Option<Box<Ready<NonZero<u16>>>>,
}

impl Change {
    pub async fn apply(&self, on: Endpoint<'_>, home: &Path) -> Result<(), SupervisorError> {
        self.obstruction().map_or(Ok(()), Err)?;
        match on {
            Endpoint::Here(Os::Macos) => launchd::apply(home, self).await?,
            Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::apply(on, home, self).await?,
        }
        match &self.ready {
            Some(ready) => wait(on, self.job.scope, &self.job.name, ready).await,
            None => Ok(()),
        }
    }

    pub(crate) fn obstruction(&self) -> Option<SupervisorError> {
        match &self.act {
            Act::Blocked(paths) => Some(SupervisorError::Overrides { name: self.job.name.clone(), scope: self.job.scope, paths: paths.clone() }),
            Act::Load(_) | Act::Reload(_) | Act::Write(_) | Act::Unchanged | Act::Remove(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub kind: Kind,
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Load(BTreeMap<PathBuf, File>),
    Reload(BTreeMap<PathBuf, File>),
    Write(BTreeMap<PathBuf, File>),
    Unchanged,
    Remove(BTreeSet<PathBuf>),
    Blocked(NEVec<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Unloaded,
    Running { pid: NonZero<u32> },
    Exited { code: u8 },
    Signalled { signal: NonZero<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub status: Status,
    pub reload: bool,
    pub drop_ins: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct Observed {
    pub held: BTreeMap<PathBuf, Vec<u8>>,
    pub loaded: BTreeMap<JobKey, Shown>,
    pub digests: BTreeMap<PathBuf, [u8; 32]>,
    pub nofile: Option<u64>,
    pub offline: BTreeSet<Scope>,
}

#[derive(Debug, Default)]
pub(crate) struct Filed {
    pub(crate) logs: Option<Logs>,
    pub(crate) words: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn own(word: &str) -> String { format!("{OWN}{word}") }

#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("{OWN}{backend}.{environment}.") }

#[must_use]
pub(crate) fn folder(os: Os, home: EngineHome<'_>) -> PathBuf {
    match (os, home) {
        (Os::Macos, EngineHome::User(home)) => home.join("Library/LaunchAgents"),
        (Os::Macos, EngineHome::System) => PathBuf::from("/Library/LaunchDaemons"),
        (Os::Linux, EngineHome::User(home)) => home.join(".config/systemd/user"),
        (Os::Linux, EngineHome::System) => PathBuf::from("/etc/systemd/system"),
    }
}

#[must_use]
pub fn job_path(os: Os, home: EngineHome<'_>, name: &str, start: Start) -> PathBuf {
    let named = |kind: Kind| folder(os, home).join(format!("{name}.{}", <&str>::from(kind)));
    match (os, start) {
        (Os::Macos, Start::Manual) => kept(home, Own::Job { name }),
        (Os::Macos, Start::Boot | Start::Login) => named(Kind::List),
        (Os::Linux, Start::Boot | Start::Login | Start::Manual) => named(Kind::Service),
    }
}

#[must_use]
pub(crate) fn uploaded<K>(prefix: &str, daemon: &Daemon<K, Scope>, home: &Path) -> Option<(PathBuf, PathBuf)> {
    match (daemon.command.program.bare(), &daemon.binary) {
        (Some(file), Binary::File(source)) => {
            let copy = kept(EngineHome::new(daemon.scope, home), Own::Upload { name: &format!("{prefix}{}", daemon.id.name()), file });
            Some((copy, PathBuf::from(source)))
        }
        (_, _) => None,
    }
}

pub fn files(os: Os, prefix: &str, daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, home: &Path) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    let (name, scoped) = (format!("{prefix}{}", daemon.id.name()), EngineHome::new(daemon.scope, home));
    let cwd = match &daemon.cwd {
        Some(cwd) => cwd.as_ref().to_owned(),
        None => text(kept(scoped, Own::Folder))?,
    };
    let program = match uploaded(prefix, daemon, home) {
        Some((copy, _)) => text(copy)?.parse::<Program>().map_err(|refusal| SupervisorError::Refused(NEVec::new(refusal)))?,
        None => daemon.command.program.clone(),
    };
    Ok(match os {
        Os::Macos => {
            let (job, log) = (job_path(os, scoped, &name, daemon.keep.start), text(kept(scoped, Own::Log { name: &name }))?);
            BTreeMap::from([(job, File { kind: Kind::List, bytes: launchd::job(&name, program.as_ref(), daemon, &log, &cwd)? })])
        }
        Os::Linux => systemd::files(prefix, &name, &program, daemon, scoped, &cwd)?,
    })
}

pub fn resolve_programs(
    daemons: Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>,
    found: &BTreeMap<(Scope, String), PathBuf>,
    within: &Subject,
) -> Result<Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>, NEVec<Refusal>> {
    let (located, refused): (Vec<_>, Vec<_>) = daemons
        .into_iter()
        .map(|daemon| match (daemon.command.program.bare(), &daemon.binary) {
            (Some(program), Binary::Present) => match found.get(&(daemon.scope, program.to_owned())).map(|answered| (answered, answered.to_str().map(str::parse::<Program>))) {
                Some((_, Some(Ok(absolute)))) if absolute.bare().is_none() => Ok(Daemon { command: CommandLine { program: absolute, ..daemon.command }, ..daemon }),
                Some((_, Some(Ok(answer)))) => Err(Refusal::Value { rule: Rule::Program, found: answer.as_ref().to_owned() }),
                Some((_, Some(Err(refused)))) => Err(refused),
                Some((answered, None)) => Err(Refusal::Value { rule: Rule::Program, found: answered.display().to_string() }),
                None => Err(Refusal::Unresolved { subject: (&daemon.id).into(), names: Subject::Program(program.to_string()), within: Box::new(within.clone()) }),
            },
            (_, _) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

pub fn plan(
    os: Os,
    prefix: &str,
    home: &Path,
    wanted: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>],
    observed: &Observed,
    within: &Subject,
) -> Result<Vec<Vec<Change>>, NEVec<SupervisorError>> {
    let Observed { held, loaded, digests, nofile, offline } = observed;
    let guarded = ["Desktop", "Documents", "Downloads"].map(|folder| home.join(folder));
    let refused = wanted.iter().filter_map(|daemon| {
        let cwd = daemon.cwd.as_ref().map(AsRef::<str>::as_ref);
        let watched = cwd.filter(|stated| guarded.iter().any(|folder| Path::new(stated).starts_with(folder)));
        match (os, daemon.scope, daemon.limits.files, *nofile, watched) {
            (Os::Macos, Scope::User | Scope::System, _, _, Some(found)) => Some(Refusal::Value { rule: Rule::WorkingDirectory, found: found.to_owned() }),
            (Os::Linux, Scope::User, Some(files), Some(hard), _) if u64::from(files.get()) > hard =>
                Some(Refusal::Unhonored { subject: Subject::from(&daemon.id).into(), field: Field::Files, by: By::Supervisor(Supervisor::Systemd), within: within.clone().into() }),
            (Os::Macos | Os::Linux, Scope::User | Scope::System, _, _, _) => None,
        }
    });
    let refused = NEVec::try_from_vec(refused.collect()).map(SupervisorError::Refused);
    let rendered = wanted.iter().map(|daemon| files(os, prefix, daemon, home).map(|files| (format!("{prefix}{}", daemon.id.name()), (daemon, files))));
    let (waiting, failed): (BTreeMap<_, _>, Vec<_>) = rendered.partition_result();
    NEVec::try_from_vec(iter::chain(refused, failed).collect()).map_or(Ok(()), Err)?;
    let named = |word: &str| Name::holds(word).then(|| format!("{prefix}{word}"));
    let scoped = |path: &Path| {
        let parent = path.parent()?;
        [Scope::User, Scope::System].into_iter().find(|&scope| parent == folder(os, EngineHome::new(scope, home)) || parent == kept(EngineHome::new(scope, home), Own::In(Subfolder::Daemons)))
    };
    let carrying = held.keys().filter_map(|path| Some(((named(path.file_name()?.to_str()?.strip_prefix(prefix)?.split_once('.')?.0)?, scoped(path)?), Some(path.clone()))));
    let listed = loaded.keys().filter_map(|JobKey { name, scope }| Some(((named(name.strip_prefix(prefix)?)?, *scope), None)));
    let present = grouped::<_, _, BTreeSet<PathBuf>>(carrying.chain(listed));
    let mut overrides = waiting
        .iter()
        .filter(|_| os == Os::Linux)
        .filter_map(|(name, (daemon, _))| {
            let shown = loaded.get(&JobKey::new(name.clone(), daemon.scope))?;
            let folder = systemd::drop_ins(EngineHome::new(daemon.scope, home), name);
            let paths = shown.drop_ins.iter().filter(|path| path.parent().and_then(Path::file_name) == folder.file_name()).cloned().collect();
            NEVec::try_from_vec(paths).map(|paths| (name.clone(), paths))
        })
        .collect::<BTreeMap<_, _>>();
    let removals = present
        .into_iter()
        .filter(|((name, _), _)| !overrides.contains_key(name))
        .filter_map(|((name, scope), paths)| {
            let own = waiting.get(&name).filter(move |(daemon, _)| daemon.scope == scope);
            let stray = paths.into_iter().filter(move |path| own.is_none_or(move |(_, written)| !written.contains_key(path))).collect::<BTreeSet<_>>();
            let removing = own.is_none() || !stray.is_empty();
            let gone = iter::chain(stray, systemd::link(os, EngineHome::new(scope, home), &name)).collect();
            removing.then(move || Change { job: JobKey::new(name, scope), act: Act::Remove(gone), upload: None, ready: None })
        })
        .collect::<Vec<_>>();
    let cleared = removals.iter().filter(|change| waiting.get(&change.job.name).is_some_and(move |(daemon, _)| daemon.scope == change.job.scope)).map(|change| change.job.name.as_str()).collect::<BTreeSet<_>>();
    let start = waiting.values().map(|(daemon, _)| (daemon.id.name(), *daemon)).collect::<BTreeMap<_, _>>();
    let layers = iter::successors(Some(start), |left| {
        let holding = left.iter().filter(move |(_, daemon)| daemon.after.iter().any(move |before| left.contains_key(before.name())));
        let next = holding.map(|(&name, &daemon)| (name, daemon)).collect::<BTreeMap<_, _>>();
        (!next.is_empty() && next.len() < left.len()).then_some(next)
    })
    .collect::<Vec<_>>();
    let blocked = layers
        .last()
        .into_iter()
        .flat_map(|left| left.values().filter(move |daemon| daemon.after.iter().any(|before| left.contains_key(before.name()))).map(|daemon| daemon.id.name().clone()))
        .collect();
    NEVec::try_from_vec(blocked).map_or(Ok(()), |jobs| Err(NEVec::new(SupervisorError::Dependencies { jobs })))?;
    let ranks = layers.into_iter().enumerate().flat_map(|(rank, layer)| layer.into_keys().map(move |name| (name, rank))).collect::<BTreeMap<_, _>>();
    let outdated = |daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>| {
        uploaded(prefix, daemon, home).is_some_and(|(copy, source)| match (digests.get(&source), digests.get(&copy)) {
            (Some(stated), Some(found)) => stated != found,
            (Some(_) | None, None) | (None, Some(_)) => true,
        })
    };
    let ranked = waiting.into_iter().map(|(name, (daemon, files))| {
        let shown = loaded.get(&JobKey::new(name.clone(), daemon.scope)).filter(|_| !cleared.contains(name.as_str()));
        let drifted = shown.is_some_and(|shown| shown.reload);
        let state = (!offline.contains(&daemon.scope)).then(|| shown.map_or(State::Unloaded, |shown| shown.status.into()));
        let act = overrides.remove(&name).map_or_else(|| decided(daemon.keep.start, state, drifted || outdated(daemon), files, held), Act::Blocked);
        let gated = match os {
            Os::Macos => daemon.keep.ready.clone().map(Box::new),
            Os::Linux => None,
        };
        let (upload, ready) = match &act {
            Act::Load(_) | Act::Reload(_) => (uploaded(prefix, daemon, home), gated),
            Act::Write(_) => (uploaded(prefix, daemon, home), None),
            Act::Unchanged | Act::Remove(_) | Act::Blocked(_) => (None, None),
        };
        (ranks.get(daemon.id.name()).copied(), [Change { job: JobKey::new(name, daemon.scope), act, upload, ready }])
    });
    let stages = grouped::<_, _, Vec<_>>(ranked).into_values();
    Ok(iter::once(removals).chain(stages).filter(|stage| !stage.is_empty()).collect())
}

pub(crate) fn decided(start: Start, state: Option<State>, outdated: bool, files: BTreeMap<PathBuf, File>, held: &BTreeMap<PathBuf, Vec<u8>>) -> Act {
    let differ = outdated || files.iter().any(|(path, file)| held.get(path) != Some(&file.bytes));
    match (state, differ, start) {
        (Some(State::Loaded), true, Start::Boot | Start::Login | Start::Manual) => Act::Reload(files),
        (Some(State::Unloaded), _, Start::Boot | Start::Login) => Act::Load(files),
        (Some(State::Unloaded), true, Start::Manual) | (None, true, Start::Boot | Start::Login | Start::Manual) => Act::Write(files),
        (Some(State::Loaded) | None, false, Start::Boot | Start::Login | Start::Manual) | (Some(State::Unloaded), false, Start::Manual) => Act::Unchanged,
    }
}

pub(crate) fn parsed(kind: Kind, bytes: &[u8]) -> Option<Filed> {
    match (kind, core::str::from_utf8(bytes)) {
        (Kind::List, Ok(_) | Err(Utf8Error { .. })) => launchd::parsed(bytes),
        (Kind::Service, Ok(unit)) => systemd::parsed(unit),
        (Kind::Service, Err(Utf8Error { .. })) => None,
        (Kind::Timer | Kind::Environment, Ok(_) | Err(Utf8Error { .. })) => Some(Filed::default()),
    }
}

pub(crate) fn text(path: PathBuf) -> Result<String, SupervisorError> { path.into_os_string().into_string().map_err(|path| SupervisorError::NonUtf8Path { path: PathBuf::from(path) }) }

pub async fn observe<K>(on: Endpoint<'_>, home: &Path, backend: &Name, environment: &Name, wanted: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<Observed, NEVec<SupervisorError>> {
    let prefix = prefixed(backend, environment);
    let places = [Scope::User, Scope::System].into_iter().flat_map(|scope| [folder(os(on), EngineHome::new(scope, home)), kept(EngineHome::new(scope, home), Own::In(Subfolder::Daemons))]);
    let filing = stream::iter(places).map(async |place| named(on, &place, &prefix).await).buffer_unordered(bound.get()).collect::<Vec<_>>();
    let uploads = wanted.iter().filter_map(|daemon| uploaded(&prefix, daemon, home));
    let digesting = stream::iter(uploads).map(async |(copy, source)| {
        let (copied, sourced) = future::join(digested(on, &copy), digested(Endpoint::Here(SYSTEM), &source)).await;
        Validated::from(copied).map2(Validated::from(sourced), |held, stated| [(copy, held), (source, stated)])
    });
    let (filed, digests) = future::join(filing, digesting.buffer_unordered(bound.get()).collect::<Vec<_>>()).await;
    let digests = digests.into_iter().collect::<Validated<Vec<_>, _>>();
    let digests = digests.map(|pairs| pairs.into_iter().flatten().filter_map(|(path, digest)| Some((path, digest?))).collect::<BTreeMap<_, _>>());
    let listing = async {
        let held = filed.into_iter().collect::<Validated<Vec<_>, _>>().ok()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let (loaded, nofile, offline) = match on {
            Endpoint::Here(Os::Macos) => (launchd::observed(&prefix, bound).await?, None, BTreeSet::new()),
            Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::observed(on, home, &prefix, &held, bound).await?,
        };
        Ok::<_, NEVec<SupervisorError>>((held, loaded, nofile, offline))
    };
    let read = match listing.await {
        Ok(read) => Validated::Good(read),
        Err(errors) => Validated::Fail(errors),
    };
    read.map2(digests, |(held, loaded, nofile, offline), digests| Observed { held, loaded, digests, nofile, offline }).ok()
}

pub async fn status(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    match on {
        Endpoint::Here(Os::Macos) => launchd::read_status(scope, name).await,
        Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::read_status(on, scope, name).await,
    }
}

pub async fn observe_remote<K>(connection: &Connection, home: &Path, backend: &Name, environment: &Name, wanted: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<Observed, NEVec<SupervisorError>> {
    systemd::recovery::recover(connection, home, &prefixed(backend, environment), bound).await?;
    observe(Endpoint::Machine(connection), home, backend, environment, wanted, bound).await
}

pub async fn apply_remote(connection: &Connection, home: &Path, name: &str, changes: &[Change], observed: &Observed) -> Result<(), NEVec<SupervisorError>> {
    systemd::recovery::reconcile(connection, home, name, changes, &observed.loaded).await
}
