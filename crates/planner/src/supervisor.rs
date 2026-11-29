use core::iter;
use core::num::{NonZero, ParseIntError};
use core::str::Utf8Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde_json::Value;
use zirbana_document::{Binary, CommandLine, Daemon, Program};
use zirbana_resolver::Keep;
use zirbana_types::{By, Field, Name, Os, Ready, Refusal, Rule, Scope, Size, Start, Stop, Subject, Supervisor, grouped};

use crate::PlanError;
use crate::folder::{Home, Own, Subfolder, digest, kept, product};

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
    pub fn of(path: &Path) -> Option<Self> {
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

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const OWN: &str = concat!(product!(), ".");

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub scope: Scope,
    pub act: Act,
    pub upload: Option<(PathBuf, PathBuf)>,
    pub ready: Option<Box<Ready<NonZero<u16>>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub kind: Kind,
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Load(BTreeMap<PathBuf, File>),
    Reload { files: BTreeMap<PathBuf, File>, within: Duration },
    Write(BTreeMap<PathBuf, File>),
    Unchanged,
    Remove { paths: BTreeSet<PathBuf>, within: Duration },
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
    pub loaded: BTreeMap<(String, Scope), Shown>,
    pub digests: BTreeMap<PathBuf, [u8; 32]>,
    pub nofile: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct Filed {
    pub(crate) limit: Option<Size>,
    pub(crate) files: Option<NonZero<u32>>,
    pub(crate) words: BTreeSet<String>,
    pub(crate) stop: Option<Duration>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn own(word: &str) -> String { format!("{OWN}{word}") }

#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("{OWN}{backend}.{environment}.") }

#[must_use]
pub const fn path(os: Os) -> &'static str {
    match os {
        Os::Macos => "/usr/bin:/bin:/usr/sbin:/sbin",
        Os::Linux => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
    }
}

#[must_use]
pub fn folder(os: Os, home: Home<'_>) -> PathBuf {
    match (os, home) {
        (Os::Macos, Home::User(home)) => home.join("Library/LaunchAgents"),
        (Os::Macos, Home::System) => PathBuf::from("/Library/LaunchDaemons"),
        (Os::Linux, Home::User(home)) => home.join(".config/systemd/user"),
        (Os::Linux, Home::System) => PathBuf::from("/etc/systemd/system"),
    }
}

#[must_use]
pub fn filed(os: Os, home: Home<'_>, name: &str, start: Start) -> PathBuf {
    let named = |kind: Kind| folder(os, home).join(format!("{name}.{}", <&str>::from(kind)));
    match (os, start) {
        (Os::Macos, Start::Manual) => kept(home, Own::Job { name }),
        (Os::Macos, Start::Boot | Start::Login) => named(Kind::List),
        (Os::Linux, Start::Boot | Start::Login | Start::Manual) => named(Kind::Service),
    }
}

#[must_use]
pub fn uploaded<K>(prefix: &str, daemon: &Daemon<K, Scope>, home: &Path) -> Option<(PathBuf, PathBuf)> {
    match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(file), Binary::File(source)) => {
            let copy = kept(Home::new(daemon.scope, home), Own::Upload { name: &format!("{prefix}{}", daemon.id.name()), file });
            Some((copy, PathBuf::from(source)))
        }
        (Program::Bare(_) | Program::Absolute(_), Binary::Present) | (Program::Absolute(_), Binary::File(_)) => None,
    }
}

pub fn files(os: Os, prefix: &str, daemon: &Daemon<Keep, Scope>, home: &Path) -> Result<BTreeMap<PathBuf, File>, PlanError> {
    let (name, scoped) = (format!("{prefix}{}", daemon.id.name()), Home::new(daemon.scope, home));
    let log = text(kept(scoped, Own::Log { name: &name }))?;
    let cwd = match &daemon.cwd {
        Some(cwd) => cwd.as_ref().to_owned(),
        None => text(kept(scoped, Own::Folder))?,
    };
    let program = match uploaded(prefix, daemon, home) {
        Some((copy, _)) => text(copy)?.parse::<Program>().map_err(|refusal| PlanError::Refused(NEVec::new(refusal)))?,
        None => daemon.command.program.clone(),
    };
    Ok(match os {
        Os::Macos => {
            let job = filed(os, scoped, &name, daemon.keep.start);
            BTreeMap::from([(job, File { kind: Kind::List, bytes: launchd::job(&name, program.as_ref(), daemon, &log, &cwd) })])
        }
        Os::Linux => systemd::files(prefix, &name, &program, daemon, scoped, &log, &cwd)?,
    })
}

pub fn located(daemons: Vec<Daemon<Keep, Scope>>, found: &BTreeMap<(Scope, String), PathBuf>, within: &Subject) -> Result<Vec<Daemon<Keep, Scope>>, NEVec<Refusal>> {
    let (located, refused): (Vec<_>, Vec<_>) = daemons
        .into_iter()
        .map(|daemon| match (&daemon.command.program, &daemon.binary) {
            (Program::Bare(program), Binary::Present) => match found.get(&(daemon.scope, program.to_string())).map(|answered| (answered, answered.to_str().map(str::parse::<Program>))) {
                Some((_, Some(Ok(absolute @ Program::Absolute(_))))) => Ok(Daemon { command: CommandLine { program: absolute, ..daemon.command }, ..daemon }),
                Some((_, Some(Ok(Program::Bare(answer))))) => Err(Refusal::Value { rule: Rule::Program, found: answer.to_string() }),
                Some((_, Some(Err(refused)))) => Err(refused),
                Some((answered, None)) => Err(Refusal::Value { rule: Rule::Program, found: answered.display().to_string() }),
                None => Err(Refusal::Unresolved { subject: (&daemon.id).into(), names: Subject::Program(program.to_string()), within: Box::new(within.clone()) }),
            },
            (Program::Absolute(_), Binary::Present | Binary::File(_)) | (Program::Bare(_), Binary::File(_)) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

pub fn shown(os: Os, name: &str, exit: u32, output: &str) -> Result<Shown, PlanError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum Answer {
        Yes,
        No,
    }
    let failed = |supervisor| PlanError::Status { supervisor, label: name.to_owned(), exit, output: output.to_owned() };
    let object = |entries: &mut dyn Iterator<Item = (&str, &str)>| Value::Object(entries.map(|(key, value)| (key.to_owned(), Value::String(value.to_owned()))).collect());
    match os {
        Os::Macos => {
            #[derive(Deserialize)]
            struct Job {
                #[serde(rename = "\"PID\"")]
                pid: Option<String>,
                #[serde(rename = "\"LastExitStatus\"")]
                wait: Option<String>,
            }
            let listed = object(&mut output.lines().filter_map(|line| line.strip_prefix('\t')?.strip_suffix(';')?.split_once(" = ")));
            let job = serde_path_to_error::deserialize::<_, Job>(listed);
            let job = job.map(|Job { pid, wait }| (pid.map(|pid| pid.parse::<NonZero<u32>>()), wait.map(|wait| wait.parse::<u16>().map(u16::to_le_bytes))));
            let status = match (exit, job) {
                (113, _) => Some(Status::Unloaded),
                (0, Ok((Some(Ok(pid)), _))) => Some(Status::Running { pid }),
                (0, Ok((None, Some(Ok([0 | 0x80, code]))))) => Some(Status::Exited { code }),
                (0, Ok((None, Some(Ok([low, _]))))) => NonZero::new(low & 0x7F).filter(|signal| signal.get() < 0x7F).map(|signal| Status::Signalled { signal }),
                (0, Ok((Some(Err(ParseIntError { .. })), _) | (None, Some(Err(ParseIntError { .. })) | None)) | Err(serde_path_to_error::Error { .. })) | (1..=112 | 114..=u32::MAX, _) => None,
            };
            status.map(|status| Shown { status, reload: false, drop_ins: Vec::new() }).ok_or_else(|| failed(Supervisor::Launchd))
        }
        Os::Linux => {
            #[derive(Deserialize)]
            #[serde(rename_all = "PascalCase")]
            struct Service {
                #[serde(rename = "MainPID")]
                main_pid: Option<String>,
                exec_main_code: Option<String>,
                exec_main_status: Option<String>,
                need_daemon_reload: Option<Answer>,
                #[serde(default)]
                drop_in_paths: String,
            }
            let service = serde_path_to_error::deserialize::<_, Service>(object(&mut output.lines().filter_map(|line| line.split_once('='))));
            let service = service.map(|Service { main_pid, exec_main_code, exec_main_status, need_daemon_reload, drop_in_paths }| {
                let read = (main_pid.map(|pid| pid.parse::<u32>().map(NonZero::new)), exec_main_code.map(|code| code.parse::<u8>()), exec_main_status.map(|ended| ended.parse::<u8>()));
                let reload = match need_daemon_reload {
                    Some(Answer::Yes) => true,
                    Some(Answer::No) | None => false,
                };
                let drop_ins = drop_in_paths.split_whitespace().map(PathBuf::from).collect();
                let status = match read {
                    (Some(Ok(Some(pid))), Some(Ok(_)), Some(Ok(_))) => Some(Status::Running { pid }),
                    (Some(Ok(None)), Some(Ok(0)), Some(Ok(_))) => Some(Status::Unloaded),
                    (Some(Ok(None)), Some(Ok(1)), Some(Ok(code))) => Some(Status::Exited { code }),
                    (Some(Ok(None)), Some(Ok(2 | 3)), Some(Ok(signal))) => NonZero::new(signal).map(|signal| Status::Signalled { signal }),
                    (Some(Ok(None)), Some(Ok(4..=u8::MAX)), Some(Ok(_)))
                    | (None | Some(Err(ParseIntError { .. })), _, _)
                    | (_, None | Some(Err(ParseIntError { .. })), _)
                    | (_, _, None | Some(Err(ParseIntError { .. }))) => None,
                };
                status.map(|status| Shown { status, reload, drop_ins })
            });
            match (exit, service) {
                (0, Ok(Some(shown))) => Ok(shown),
                (0, Ok(None) | Err(serde_path_to_error::Error { .. })) | (1..=u32::MAX, _) => Err(failed(Supervisor::Systemd)),
            }
        }
    }
}

#[must_use]
pub fn disabled(printed: &str, label: &str) -> bool {
    printed.lines().any(|line| line.trim().strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

#[must_use]
pub fn labels(printed: &str, prefix: &str) -> BTreeSet<String> {
    let section = printed.lines().map(str::trim).skip_while(|line| line.strip_suffix(" = {") != Some("services")).skip(1);
    let listed = section.take_while(|line| line.strip_prefix('}').is_none()).filter_map(|line| line.rsplit_once(char::is_whitespace));
    listed.map(|(_, label)| label).filter(|label| label.starts_with(prefix)).map(str::to_owned).collect()
}

pub fn planned(os: Os, prefix: &str, home: &Path, wanted: &[Daemon<Keep, Scope>], observed: &Observed, within: &Subject) -> Result<Vec<Vec<Change>>, NEVec<PlanError>> {
    let Observed { held, loaded, digests, nofile } = observed;
    let guarded = ["Desktop", "Documents", "Downloads"].map(|folder| home.join(folder));
    let refused = wanted.iter().filter_map(|daemon| {
        let cwd = daemon.cwd.as_ref().map(AsRef::<str>::as_ref);
        let watched = cwd.filter(|stated| guarded.iter().any(|folder| Path::new(stated).starts_with(folder)));
        match (os, daemon.scope, daemon.limits.files, *nofile, watched) {
            (Os::Macos, _, _, _, Some(found)) => Some(Refusal::Value { rule: Rule::WorkingDirectory, found: found.to_owned() }),
            (Os::Linux, Scope::User, Some(files), Some(hard), _) if u64::from(files.get()) > hard =>
                Some(Refusal::Unhonored { subject: Subject::from(&daemon.id).into(), field: Field::Files, by: By::Supervisor(Supervisor::Systemd), within: within.clone().into() }),
            (Os::Macos | Os::Linux, Scope::User | Scope::System, _, _, _) => None,
        }
    });
    let refused = NEVec::try_from_vec(refused.collect()).map(PlanError::Refused);
    let rendered = wanted.iter().map(|daemon| files(os, prefix, daemon, home).map(|files| (format!("{prefix}{}", daemon.id.name()), (daemon, files))));
    let (waiting, failed): (BTreeMap<_, _>, Vec<_>) = rendered.partition_result();
    NEVec::try_from_vec(iter::chain(refused, failed).collect()).map_or(Ok(()), Err)?;
    let named = |word: &str| match Name::try_new(word) {
        Ok(name) => Some(format!("{prefix}{name}")),
        Err(
            Refusal::Value { rule: _, found: _ }
            | Refusal::Duplicate { subject: _, by: _ }
            | Refusal::Unresolved { subject: _, names: _, within: _ }
            | Refusal::Unhonored { subject: _, field: _, by: _, within: _ }
            | Refusal::Cycle { daemon: _, within: _ },
        ) => None,
    };
    let scoped = |path: &Path| {
        let parent = path.parent()?;
        [Scope::User, Scope::System].into_iter().find(|scope| parent == folder(os, Home::new(*scope, home)) || parent == kept(Home::new(*scope, home), Own::In(Subfolder::Daemons)))
    };
    let carrying = held.keys().filter_map(|path| Some(((named(path.file_name()?.to_str()?.strip_prefix(prefix)?.split_once('.')?.0)?, scoped(path)?), Some(path.clone()))));
    let listed = loaded.keys().filter_map(|(name, scope)| Some(((named(name.strip_prefix(prefix)?)?, *scope), None)));
    let present = grouped::<_, _, BTreeSet<PathBuf>>(carrying.chain(listed));
    let removals = present
        .into_iter()
        .filter_map(|((name, scope), paths)| {
            let own = waiting.get(&name).filter(move |(daemon, _)| daemon.scope == scope);
            let stray = paths.into_iter().filter(move |path| own.is_none_or(move |(_, written)| !written.contains_key(path))).collect::<BTreeSet<_>>();
            let (removing, deadline) = (own.is_none() || !stray.is_empty(), bounded(stray.iter().filter_map(|path| Some((Kind::of(path)?, held.get(path)?)))));
            let gone = iter::chain(stray, systemd::link(os, Home::new(scope, home), &name)).collect();
            removing.then(move || Change { name, scope, act: Act::Remove { paths: gone, within: deadline }, upload: None, ready: None })
        })
        .collect::<Vec<_>>();
    let cleared = removals.iter().filter(|change| waiting.get(&change.name).is_some_and(move |(daemon, _)| daemon.scope == change.scope)).map(|change| change.name.as_str()).collect::<BTreeSet<_>>();
    let start = waiting.values().map(|(daemon, _)| (daemon.id.name(), *daemon)).collect::<BTreeMap<_, _>>();
    let layers = iter::successors(Some(start), |left| {
        let holding = left.iter().filter(move |(_, daemon)| daemon.after.iter().any(move |before| left.contains_key(before.name())));
        let next = holding.map(|(name, daemon)| (*name, *daemon)).collect::<BTreeMap<_, _>>();
        match (left.is_empty(), next.len() == left.len()) {
            (true, _) => None,
            (false, true) => Some(BTreeMap::new()),
            (false, false) => Some(next),
        }
    });
    let ranks = layers.enumerate().flat_map(|(rank, layer)| layer.into_keys().map(move |name| (name, rank))).collect::<BTreeMap<_, _>>();
    let outdated = |daemon: &Daemon<Keep, Scope>| {
        uploaded(prefix, daemon, home).is_some_and(|(copy, source)| match (digests.get(&source), digests.get(&copy)) {
            (Some(stated), Some(found)) => stated != found,
            (Some(_) | None, None) | (None, Some(_)) => true,
        })
    };
    let ranked = waiting.into_iter().map(|(name, (daemon, files))| {
        let shown = loaded.get(&(name.clone(), daemon.scope)).filter(|_| !cleared.contains(name.as_str()));
        let drifted = shown.is_some_and(|Shown { status: _, reload, drop_ins }| *reload || drop_ins.iter().any(|path| path.starts_with(folder(os, Home::new(daemon.scope, home)))));
        let state = shown.map_or(State::Unloaded, |shown| shown.status.into());
        let act = decided(daemon.keep.start, Some(state), drifted || outdated(daemon), files, held);
        let gated = match os {
            Os::Macos => daemon.keep.ready.clone().map(Box::new),
            Os::Linux => None,
        };
        let (upload, ready) = match &act {
            Act::Load(_) | Act::Reload { files: _, within: _ } => (uploaded(prefix, daemon, home), gated),
            Act::Write(_) => (uploaded(prefix, daemon, home), None),
            Act::Unchanged | Act::Remove { paths: _, within: _ } => (None, None),
        };
        (ranks.get(daemon.id.name()).copied(), [Change { name, scope: daemon.scope, act, upload, ready }])
    });
    let stages = grouped::<_, _, Vec<_>>(ranked).into_values();
    Ok(iter::once(removals).chain(stages).filter(|stage| !stage.is_empty()).collect())
}

#[must_use]
pub fn tend(home: Home<'_>) -> String { own(&format!("tend.{}", digest(&kept(home, Own::Folder)))) }

pub fn timer(os: Os, home: Home<'_>) -> Result<BTreeMap<PathBuf, File>, PlanError> {
    let name = tend(home);
    let swept = match home {
        Home::User(home) => vec!["--home".to_owned(), text(home.to_owned())?],
        Home::System => vec!["--system".to_owned()],
    };
    let copy = text(kept(home, Own::Engine { version: env!("CARGO_PKG_VERSION") }))?;
    let tended = iter::chain([copy.as_str(), "tend"], swept.iter().map(String::as_str));
    Ok(match os {
        Os::Macos => {
            let job = filed(os, home, &name, Start::Login);
            let log = text(kept(home, Own::Log { name: &name }))?;
            let removed = [text(job.clone())?, log.clone(), text(kept(home, Own::In(Subfolder::Logs)))?, text(kept(home, Own::Folder))?];
            BTreeMap::from([(job, File { kind: Kind::List, bytes: launchd::timer(&name, home.scope(), &removed, tended, &log) })])
        }
        Os::Linux => systemd::timer(&folder(os, home), &name, home.scope(), tended)?,
    })
}

pub(crate) fn decided(start: Start, state: Option<State>, outdated: bool, files: BTreeMap<PathBuf, File>, held: &BTreeMap<PathBuf, Vec<u8>>) -> Act {
    let differ = outdated || files.iter().any(|(path, file)| held.get(path) != Some(&file.bytes));
    match (state, differ, start) {
        (Some(State::Loaded), true, _) => Act::Reload { within: bounded(files.iter().filter_map(|(path, file)| Some((file.kind, held.get(path)?)))), files },
        (Some(State::Unloaded), _, Start::Boot | Start::Login) => Act::Load(files),
        (Some(State::Unloaded), true, Start::Manual) | (None, true, _) => Act::Write(files),
        (Some(State::Loaded) | None, false, _) | (Some(State::Unloaded), false, Start::Manual) => Act::Unchanged,
    }
}

pub(crate) fn parsed(kind: Kind, bytes: &[u8]) -> Filed {
    match (kind, core::str::from_utf8(bytes)) {
        (Kind::List, Ok(_) | Err(Utf8Error { .. })) => launchd::parsed(bytes),
        (Kind::Service, Ok(unit)) => systemd::parsed(unit),
        (Kind::Service, Err(Utf8Error { .. })) | (Kind::Timer | Kind::Environment, Ok(_) | Err(Utf8Error { .. })) => Filed::default(),
    }
}

fn bounded<'held>(mut held: impl Iterator<Item = (Kind, &'held Vec<u8>)>) -> Duration {
    let stated = held.find_map(|(kind, bytes)| parsed(kind, bytes).stop);
    stated.unwrap_or_else(|| Duration::from(Stop::within())) + Duration::from_secs(1)
}

fn text(path: PathBuf) -> Result<String, PlanError> { path.into_os_string().into_string().map_err(|path| PlanError::Path { path: PathBuf::from(path) }) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod launchd;
mod systemd;
