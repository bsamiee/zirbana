use core::iter;
use core::num::NonZero;
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{Stream, StreamExt, future, stream};
use hyper::body::Bytes;
use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::Direction;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::Deserialize;
use validated::Validated;
use zirbana_document::error::{By, Field, Refusal, Rule, Subject, grouped};
use zirbana_document::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use zirbana_document::host::{Os, SYSTEM, Scope, Supervisor};
use zirbana_document::local::{Binary, CommandLine, Daemon, Logs, Program};
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Ready, Restart, Signal, Start};

use crate::endpoint::{Endpoint, command, digested, named, os, output};
use crate::error::SupervisorError;
use crate::probe::wait;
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
    #[must_use]
    pub const fn new(name: String, scope: Scope) -> Self { Self { name, scope } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Start,
    Restart,
    Stop,
    Enable,
    Disable,
    Signal(Signal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub job: JobKey,
    pub act: Act,
    pub upload: Option<(PathBuf, PathBuf)>,
    pub ready: Option<Box<Ready<NonZero<u16>>>>,
}

#[derive(Debug, Default)]
pub struct Plan {
    stages: Vec<Vec<Transition>>,
    pending: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
enum Persistence {
    None,
    Online,
    Offline { changed: bool },
}

#[derive(Debug)]
struct Transition {
    name: String,
    changes: Vec<Change>,
    after: BTreeSet<String>,
    before: BTreeMap<JobKey, Shown>,
    persistence: Persistence,
}

impl Plan {
    pub fn stages(&self) -> impl Iterator<Item = impl Iterator<Item = &Change>> { self.stages.iter().map(|stage| stage.iter().flat_map(|transition| &transition.changes)) }

    #[must_use]
    pub fn then(mut self, other: Self) -> Self {
        self.stages.extend(other.stages);
        self.pending.extend(other.pending);
        self
    }

    pub fn pending(&self) -> impl Iterator<Item = &Path> { self.pending.iter().map(PathBuf::as_path) }

    pub async fn apply(&self, on: Endpoint<'_>, home: &Path, bound: NonZero<usize>) -> Result<(), NEVec<SupervisorError>> {
        let pending = self.pending.iter().map(|path| SupervisorError::Pending { path: path.clone() }).collect();
        NEVec::try_from_vec(pending).map_or(Ok(()), Err)?;
        let persist = self.stages.iter().flatten().any(|transition| !matches!(transition.persistence, Persistence::None) && !obstructed(&transition.changes));
        let persistence = future::OptionFuture::from(persist.then(|| systemd::ensure_linger(on))).await.transpose();
        let unavailable = persistence.is_err();
        let mut failed = BTreeSet::new();
        let mut failures = persistence.err().into_iter().collect::<Vec<_>>();
        for stage in &self.stages {
            let reconcile = async |transition| reconcile_transition(on, home, &failed, unavailable, transition).await;
            let outcomes = match os(on) {
                Os::Macos => stream::iter(stage).map(reconcile).buffered(bound.get()).collect::<Vec<_>>().await,
                Os::Linux => {
                    let (mut user, mut system, mut both) = (Vec::new(), Vec::new(), Vec::new());
                    for transition in stage {
                        let touches = |scope| transition.changes.iter().any(|change| !matches!(change.act, Act::Unchanged | Act::Blocked(_)) && change.job.scope == scope);
                        match (touches(Scope::User), touches(Scope::System)) {
                            (true, false) => user.push(transition),
                            (false, true) => system.push(transition),
                            (true, true) | (false, false) => both.push(transition),
                        }
                    }
                    stream::iter([user, system])
                        .map(async |items| stream::iter(items).then(reconcile).collect::<Vec<_>>().await)
                        .buffered(bound.get())
                        .flat_map(stream::iter)
                        .chain(stream::iter(both).then(reconcile))
                        .collect::<Vec<_>>()
                        .await
                }
            };
            outcomes.into_iter().filter_map(Result::err).for_each(|(name, errors)| {
                failed.insert(name);
                failures.extend(errors);
            });
        }
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    }
}

fn obstructed(changes: &[Change]) -> bool { changes.iter().any(|change| change.obstruction().is_some()) }

const fn active(shown: &Shown) -> bool { matches!(shown.activity, Some(Activity::Active | Activity::Activating | Activity::Reloading)) }

async fn reconcile_transition(
    on: Endpoint<'_>,
    home: &Path,
    failed: &BTreeSet<String>,
    unavailable: bool,
    transition: &Transition,
) -> Result<(), (String, NEVec<SupervisorError>)> {
    let Transition { name, changes, after, before, persistence } = transition;
    let affected = after.iter().filter(|dependency| failed.contains(*dependency)).cloned().collect();
    let blocked = obstructed(changes);
    let result = match (NEVec::try_from_vec(affected), unavailable, *persistence, blocked) {
        (Some(dependencies), _, _, _) => Err(NEVec::new(SupervisorError::BlockedBy { name: name.clone(), dependencies })),
        (None, true, Persistence::Online | Persistence::Offline { .. }, false) => Err(NEVec::new(SupervisorError::UserManager { name: name.clone() })),
        (None, false, Persistence::Offline { changed }, false) => match status(on, Scope::User, name).await {
            Ok(live) => {
                let job = JobKey::new(name.clone(), Scope::User);
                let cleared = changes.iter().any(|change| change.job == job && matches!(change.act, Act::Remove(_)));
                let mut prior = before.clone();
                prior.insert(job.clone(), live.clone());
                let upgrade = active(&live) && (changed || live.reload) && !cleared && changes.iter().any(|change| change.job == job && matches!(change.act, Act::Load(_)));
                let promoted = upgrade.then(|| changes.iter().map(|change| change.promoted(&job)).collect::<Vec<_>>());
                crate::recovery::reconcile(on, home, name, promoted.as_deref().unwrap_or(changes.as_slice()), &prior).await
            }
            Err(error) => Err(NEVec::new(error)),
        },
        (None, _, _, _) => crate::recovery::reconcile(on, home, name, changes, before).await,
    };
    result.map_err(|errors| (name.clone(), errors))
}

impl Change {
    fn promoted(&self, job: &JobKey) -> Self {
        let mut change = self.clone();
        if change.job == *job && let Act::Load(files) = change.act {
            change.act = Act::Reload(files);
        }
        change
    }

    pub async fn apply(&self, on: Endpoint<'_>, home: &Path) -> Result<(), SupervisorError> {
        self.obstruction().map_or(Ok(()), Err)?;
        let JobKey { name, scope } = &self.job;
        match (on, &self.act) {
            (_, Act::Unchanged) => Ok(()),
            (Endpoint::Here(platform), _) if platform != SYSTEM => self.enact(on, home).await,
            _ => {
                let timer = self.paths().any(|path| Kind::of(path) == Some(Kind::Timer));
                let (before, woke) = match (os(on), timer) {
                    (Os::Macos, _) => (Some(launchd::read_status(*scope, name).await?), false),
                    (Os::Linux, true) => {
                        future::OptionFuture::from((matches!(self.act, Act::Load(_) | Act::Reload(_) | Act::Write(_)) && *scope == Scope::User).then(|| systemd::ensure_linger(on)))
                            .await
                            .transpose()?;
                        let shown = systemd::timed(on, *scope, name).await?.map(|schedule| Shown {
                            status: schedule.last_run,
                            activity: Some(if schedule.active { Activity::Active } else { Activity::Inactive }),
                            ..Shown::default()
                        });
                        (shown, false)
                    }
                    (Os::Linux, false) => {
                        let online = systemd::managed(on, *scope).await?;
                        let woke = match (online, *scope, &self.act) {
                            (false, Scope::User, Act::Load(_) | Act::Reload(_)) => {
                                systemd::ensure_linger(on).await?;
                                true
                            }
                            _ => false,
                        };
                        let shown = future::OptionFuture::from((online || (woke && systemd::managed(on, *scope).await?)).then(|| status(on, *scope, name))).await.transpose()?;
                        (shown, woke)
                    }
                };
                let promoted = (woke && before.as_ref().is_some_and(active) && matches!(self.act, Act::Load(_))).then(|| self.promoted(&self.job));
                let change = promoted.as_ref().unwrap_or(self);
                let before = before.map(|prior| (self.job.clone(), prior)).into_iter().collect();
                crate::recovery::reconcile(on, home, name, core::slice::from_ref(change), &before).await.map_err(|failures| match <[SupervisorError; 1]>::try_from(Vec::from(failures)) {
                    Ok([only]) => only,
                    Err(errors) => SupervisorError::Settlement { failures: errors },
                })
            }
        }
    }

    pub(crate) async fn enact(&self, on: Endpoint<'_>, home: &Path) -> Result<(), SupervisorError> {
        match on {
            Endpoint::Here(Os::Macos) => launchd::apply(home, self).await?,
            Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::apply(on, home, self).await?,
        }
        match &self.ready {
            Some(ready) => wait(on, self.job.scope, &self.job.name, ready).await,
            None => Ok(()),
        }
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        match &self.act {
            Act::Load(files) | Act::Reload(files) | Act::Write(files) => Some(itertools::Either::Left(files.keys())),
            Act::Remove(paths) => Some(itertools::Either::Right(paths.iter())),
            Act::Unchanged | Act::Blocked(_) => None,
        }
        .into_iter()
        .flatten()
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Load(BTreeMap<PathBuf, File>),
    Reload(BTreeMap<PathBuf, File>),
    Write(BTreeMap<PathBuf, File>),
    Unchanged,
    Remove(BTreeSet<PathBuf>),
    Blocked(NEVec<PathBuf>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Unloaded,
    Running {
        pid: NonZero<u32>,
    },
    Exited {
        code: u8,
    },
    Signalled {
        signal: NonZero<u8>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    Active,
    Activating,
    Reloading,
    Deactivating,
    Inactive,
    Failed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shown {
    pub status: Status,
    pub reload: bool,
    pub drop_ins: Vec<PathBuf>,
    pub activity: Option<Activity>,
    pub enabled: Option<bool>,
    pub fragment: Option<PathBuf>,
    pub masked: bool,
    pub restarts: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Observed {
    pub held: BTreeMap<PathBuf, Vec<u8>>,
    pub loaded: BTreeMap<JobKey, Shown>,
    pub digests: BTreeMap<PathBuf, [u8; 32]>,
    pub nofile: Option<u64>,
    pub offline: BTreeSet<Scope>,
    pub pending: BTreeSet<PathBuf>,
    pub remote: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Filed {
    pub(crate) logs: Option<Logs>,
    pub(crate) words: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn own(word: &str) -> String { format!("{RESOURCE_PREFIX}{word}") }

#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("{RESOURCE_PREFIX}{backend}.{environment}.") }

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
        (Os::Macos, Start::Manual) => home.path(Location::Job { name }),
        (Os::Macos, Start::Boot | Start::Login) => named(Kind::List),
        (Os::Linux, Start::Boot | Start::Login | Start::Manual) => named(Kind::Service),
    }
}

#[must_use]
pub(crate) fn uploaded<K>(prefix: &str, daemon: &Daemon<K, Scope>, home: &Path) -> Option<(PathBuf, PathBuf)> {
    match (daemon.command.program.bare(), &daemon.binary) {
        (Some(file), Binary::File(source)) => {
            let copy = EngineHome::new(daemon.scope, home).path(Location::Upload { name: &format!("{prefix}{}", daemon.id.name()), file });
            Some((copy, PathBuf::from(source)))
        }
        (_, _) => None,
    }
}

pub fn files(os: Os, prefix: &str, daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, home: &Path) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    let (name, scoped) = (format!("{prefix}{}", daemon.id.name()), EngineHome::new(daemon.scope, home));
    let cwd = match &daemon.cwd {
        Some(cwd) => cwd.as_ref().to_owned(),
        None => text(scoped.path(Location::Data))?,
    };
    let program = match uploaded(prefix, daemon, home) {
        Some((copy, _)) => text(copy)?.parse::<Program>().map_err(|refusal| SupervisorError::Refused(NEVec::new(refusal)))?,
        None => daemon.command.program.clone(),
    };
    Ok(match os {
        Os::Macos => {
            let (job, log) = (job_path(os, scoped, &name, daemon.keep.start), text(scoped.path(Location::Log { name: &name }))?);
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
                None => Err(Refusal::Unresolved { subject: (&daemon.id).into(), names: Subject::Program(program.to_owned()), within: Box::new(within.clone()) }),
            },
            (_, _) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

pub fn plan(os: Os, prefix: &str, home: &Path, wanted: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>], observed: &Observed, within: &Subject) -> Result<Plan, NEVec<SupervisorError>> {
    let Observed { held, loaded, digests, nofile, offline, pending, remote } = observed;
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
    let duplicates = wanted.iter().map(|daemon| daemon.id.name()).duplicates().unique().map(|name| SupervisorError::DuplicateJob { name: name.to_string() });
    let rendered = wanted.iter().map(|daemon| files(os, prefix, daemon, home).map(|files| (format!("{prefix}{}", daemon.id.name()), (daemon, files))));
    let (waiting, failed): (BTreeMap<_, _>, Vec<_>) = rendered.partition_result();
    NEVec::try_from_vec(iter::chain(refused, failed).chain(duplicates).collect()).map_or(Ok(()), Err)?;
    let named = |word: &str| Name::holds(word).then(|| format!("{prefix}{word}"));
    let scoped = |path: &Path| {
        let parent = path.parent()?;
        [Scope::User, Scope::System]
            .into_iter()
            .find(|&scope| parent == folder(os, EngineHome::new(scope, home)) || parent == EngineHome::new(scope, home).path(Location::Directory(Directory::Daemons)))
    };
    let artifact = |path: &Path| Some((named(path.file_stem()?.to_str()?.strip_prefix(prefix)?)?, scoped(path)?, Kind::of(path)?));
    let timers = held
        .iter()
        .filter_map(|(path, bytes)| {
            let (name, scope, kind) = artifact(path)?;
            match (kind, os) {
                (Kind::Timer, Os::Linux) => Some(((name, scope), path)),
                (Kind::List, Os::Macos) if launchd::is_scheduled(bytes) => Some(((name, scope), path)),
                _ => None,
            }
        })
        .collect::<BTreeMap<_, _>>();
    let carrying = held.keys().filter_map(|path| {
        let (name, scope, kind) = artifact(path)?;
        matches!((os, kind), (Os::Linux, Kind::Service | Kind::Environment) | (Os::Macos, Kind::List)).then_some(((name, scope), Some(path.clone())))
    });
    let listed = loaded.keys().filter_map(|JobKey { name, scope }| Some(((named(name.strip_prefix(prefix)?)?, *scope), None)));
    let present = grouped::<_, _, BTreeSet<PathBuf>>(carrying.chain(listed));
    let mut overrides = waiting
        .iter()
        .filter_map(|(name, (daemon, files))| {
            let timer = timers.get(&(name.clone(), daemon.scope)).map(|path| (*path).clone());
            let manager = loaded.get(&JobKey::new(name.clone(), daemon.scope)).filter(|_| os == Os::Linux).into_iter();
            let extras = manager.flat_map(|shown| {
                let scope = EngineHome::new(daemon.scope, home);
                let folder = systemd::drop_ins(scope, name);
                let foreign = shown.fragment.as_ref().filter(|path| !files.contains_key(*path));
                let masked = shown.masked.then(|| job_path(os, scope, name, daemon.keep.start));
                shown.drop_ins.iter().filter(move |path| path.parent().and_then(Path::file_name) == folder.file_name()).cloned().chain(foreign.cloned()).chain(masked)
            });
            let paths = extras.chain(timer).unique().collect();
            NEVec::try_from_vec(paths).map(|paths| (name.clone(), paths))
        })
        .collect::<BTreeMap<_, _>>();
    let removals = present.into_iter().filter(|(key @ (name, _), _)| !overrides.contains_key(name) && !timers.contains_key(key)).filter_map(|((name, scope), paths)| {
        let own = waiting.get(&name).filter(move |(daemon, _)| daemon.scope == scope);
        let stray = paths.into_iter().filter(move |path| own.is_none_or(move |(_, written)| !written.contains_key(path))).collect::<BTreeSet<_>>();
        let removing = own.is_none() || !stray.is_empty();
        let gone = iter::chain(stray, systemd::link(os, EngineHome::new(scope, home), &name)).collect();
        removing.then(move || (name.clone(), [Change { job: JobKey::new(name, scope), act: Act::Remove(gone), upload: None, ready: None }]))
    });
    let mut removals = grouped::<_, _, Vec<_>>(removals);
    let known = waiting.values().map(|(daemon, _)| daemon.id.name()).collect::<BTreeSet<_>>();
    let mut graph = DiGraphMap::<&Name, ()>::new();
    known.iter().copied().for_each(|name| {
        graph.add_node(name);
    });
    waiting.values().for_each(|(daemon, _)| {
        daemon.after.iter().filter_map(|before| known.get(before.name())).for_each(|&before| {
            graph.add_edge(before, daemon.id.name(), ());
        })
    });
    let sorted = toposort(&graph, None).map_err(|cycle| {
        let jobs = tarjan_scc(&graph)
            .into_iter()
            .filter(|component| match component.as_slice() {
                [] => false,
                [name] => graph.contains_edge(*name, *name),
                _ => true,
            })
            .flatten()
            .cloned()
            .sorted()
            .collect();
        SupervisorError::Dependencies { jobs: NEVec::try_from_vec(jobs).unwrap_or_else(|| NEVec::new(cycle.node_id().clone())) }
    })?;
    let mut ranks = BTreeMap::<_, usize>::new();
    sorted.into_iter().for_each(|name| {
        let rank = graph.neighbors_directed(name, Direction::Incoming).filter_map(|parent| ranks.get(&parent)).map(|rank| rank + 1).max().unwrap_or(0);
        ranks.insert(name, rank);
    });
    let transition = |name, changes: Vec<Change>, after, persistence| {
        let before = changes.iter().filter_map(|change| loaded.get(&change.job).cloned().map(|shown| (change.job.clone(), shown))).collect();
        Transition { name, changes, after, before, persistence }
    };
    let ranked = waiting.into_iter().map(|(name, (daemon, files))| {
        let mut changes = removals.remove(&name).unwrap_or_default();
        let job = JobKey::new(name.clone(), daemon.scope);
        let cleared = changes.iter().any(|change| change.job == job);
        let shown = loaded.get(&job).filter(|_| !cleared);
        let drifted = shown.is_some_and(|shown| shown.reload);
        let persistent_user = *remote && daemon.scope == Scope::User && daemon.keep.start != Start::Manual && !offline.contains(&Scope::System);
        let state = (persistent_user || !offline.contains(&daemon.scope)).then(|| {
            shown.map_or(State::Unloaded, |shown| match (daemon.keep.start, daemon.keep.restart, shown.activity, shown.status) {
                (Start::Boot | Start::Login, Restart::Never, Some(Activity::Inactive), Status::Exited { .. }) | (_, _, Some(Activity::Active | Activity::Activating | Activity::Reloading), _) =>
                    State::Loaded,
                (Start::Boot | Start::Login, _, Some(Activity::Inactive | Activity::Failed | Activity::Deactivating), _) => State::Unloaded,
                _ => shown.status.into(),
            })
        });
        let start = daemon.keep.start;
        let pending_upload = uploaded(prefix, daemon, home);
        let outdated = drifted || pending_upload.as_ref().is_some_and(|(copy, source)| {
            cleared || !matches!((digests.get(source), digests.get(copy)), (Some(stated), Some(found)) if stated == found)
        });
        let content_changed = outdated || files.iter().any(|(path, file)| held.get(path) != Some(&file.bytes));
        let persistence = match (persistent_user, offline.contains(&Scope::User)) {
            (false, _) => Persistence::None,
            (true, false) => Persistence::Online,
            (true, true) => Persistence::Offline { changed: content_changed },
        };
        let act = overrides.remove(&name).map_or_else(
            || match (start, shown.and_then(|shown| shown.enabled), state) {
                (Start::Manual, Some(true), _) if !content_changed => Act::Write(files),
                (Start::Boot | Start::Login, Some(false), Some(State::Loaded)) if !content_changed => Act::Load(files),
                _ => decided(start, state, outdated, files, held),
            },
            Act::Blocked,
        );
        let gated = match os {
            Os::Macos => daemon.keep.ready.clone().map(Box::new),
            Os::Linux => None,
        };
        let (upload, ready) = match &act {
            Act::Load(_) | Act::Reload(_) => (pending_upload, gated),
            Act::Write(_) => (pending_upload, None),
            Act::Unchanged | Act::Remove(_) | Act::Blocked(_) => (None, None),
        };
        changes.push(Change { job, act, upload, ready });
        let after = graph.neighbors_directed(daemon.id.name(), Direction::Incoming).map(|parent| format!("{prefix}{parent}")).collect();
        (ranks.get(daemon.id.name()).copied().unwrap_or_default(), [transition(name, changes, after, persistence)])
    });
    let stages = grouped::<_, _, Vec<_>>(ranked).into_values();
    let retirement = removals.into_iter().map(|(name, changes)| transition(name, changes, BTreeSet::new(), Persistence::None)).collect::<Vec<_>>();
    Ok(Plan { stages: iter::once(retirement).chain(stages).filter(|stage| !stage.is_empty()).collect(), pending: pending.clone() })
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

pub async fn observe<K>(on: Endpoint<'_>, home: &Path, prefix: &str, wanted: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<Observed, NEVec<SupervisorError>> {
    let places = [Scope::User, Scope::System].into_iter().flat_map(|scope| {
        let scoped = EngineHome::new(scope, home);
        [folder(os(on), scoped), scoped.path(Location::Directory(Directory::Daemons))].map(|path| (scope, path))
    });
    let filing = stream::iter(places).map(async |(scope, place)| named(on, scope, &place, prefix).await).buffer_unordered(bound.get()).collect::<Vec<_>>();
    let uploads = wanted.iter().filter_map(|daemon| uploaded(prefix, daemon, home).map(|upload| (daemon.scope, upload)));
    let digesting = stream::iter(uploads).map(async |(scope, (copy, source))| {
        let (copied, sourced) = future::join(digested(on, scope, &copy), digested(Endpoint::Here(SYSTEM), Scope::User, &source)).await;
        Validated::from(copied).map2(Validated::from(sourced), |held, stated| [(copy, held), (source, stated)])
    });
    let pending = crate::recovery::pending(on, home, prefix);
    let (filed, digests, pending) = future::join3(filing, digesting.buffer_unordered(bound.get()).collect::<Vec<_>>(), pending).await;
    let digests = digests.into_iter().collect::<Validated<Vec<_>, _>>();
    let digests = digests.map(|pairs| pairs.into_iter().flatten().filter_map(|(path, digest)| Some((path, digest?))).collect::<BTreeMap<_, _>>());
    let listing = async {
        let held = filed.into_iter().collect::<Validated<Vec<_>, _>>().ok()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let (loaded, nofile, offline) = match on {
            Endpoint::Here(Os::Macos) => (launchd::observed(prefix, bound).await?, None, BTreeSet::new()),
            Endpoint::Here(Os::Linux) | Endpoint::Machine(_) =>
                systemd::observed(on, home, prefix, &held, wanted.iter().any(|daemon| daemon.scope == Scope::User && daemon.limits.files.is_some())).await?,
        };
        Ok::<_, NEVec<SupervisorError>>((held, loaded, nofile, offline))
    };
    let read = match Box::pin(listing).await {
        Ok(read) => Validated::Good(read),
        Err(errors) => Validated::Fail(errors),
    };
    let pending = match pending {
        Ok(pending) => Validated::Good(pending),
        Err(errors) => Validated::Fail(errors),
    };
    read.map3(digests, pending, |(held, loaded, nofile, offline), digests, pending| Observed { held, loaded, digests, nofile, offline, pending, remote: matches!(on, Endpoint::Machine(_)) }).ok()
}

pub async fn status(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    match on {
        Endpoint::Here(Os::Macos) => launchd::read_status(scope, name).await,
        Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::read_status(on, scope, name).await,
    }
}

pub async fn control(on: Endpoint<'_>, home: &Path, job: &JobKey, action: Control) -> Result<(), SupervisorError> {
    match on {
        Endpoint::Here(Os::Macos) => launchd::control(home, job, action).await,
        Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::control(on, job, action).await,
    }
}

pub async fn logs(on: Endpoint<'_>, home: &Path, JobKey { name, scope }: &JobKey, tail: usize, follow: bool) -> Result<impl Stream<Item = Result<Bytes, SupervisorError>> + use<>, SupervisorError> {
    let lines = tail.to_string();
    let invocation = match os(on) {
        Os::Macos => {
            let mut called = command(on, *scope, "tail");
            called.args(["-n", &lines]).args(follow.then_some("-F")).arg(EngineHome::new(*scope, home).path(Location::Log { name }));
            called
        }
        Os::Linux => {
            let unit = format!("{name}.service");
            let mut called = command(on, *scope, "journalctl");
            called.args(["--no-pager", "--output=json", "--lines", &lines])
                .args((*scope == Scope::User).then_some("--user"))
                .args(["--unit", &unit])
                .args(follow.then_some("--follow"));
            called
        }
    };
    output(on, invocation).await
}

pub async fn recover(on: Endpoint<'_>, home: &Path, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<SupervisorError>> { crate::recovery::recover(on, home, prefix, bound).await }
