use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures::future;
use nonempty_collections::NEVec;
use tokio::task;
use validated::Validated;
use zirbana_document::error::grouped;
use zirbana_document::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME, path_digest};
use zirbana_document::host::{HOUSEKEEPING_MINUTES, Os, SYSTEM, Scope};
use zirbana_document::local::{CommandLine, Logs, Program};
use zirbana_document::measure::{Duration, Size};
use zirbana_document::process::Start;

use crate::endpoint::{Endpoint, digested, entries, named, os};
use crate::error::SupervisorError;
use crate::jobs::{Change, File, JobKey, Kind, State, folder, job_path, own, parsed, text};
use crate::schedule::{Schedule, ScheduledJob, evidence, transition};
use crate::systemd;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Held {
    pub copies: BTreeMap<String, PathBuf>,
    pub jobs: BTreeMap<PathBuf, Vec<u8>>,
    pub logs: BTreeMap<String, u64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trim {
    pub copies: BTreeSet<String>,
    pub rotated: BTreeMap<String, BTreeSet<NonZero<u32>>>,
    pub removed: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Install {
    pub version: String,
    pub differs: bool,
    pub timer: Change,
}

impl Install {
    #[must_use]
    pub fn plan(home: EngineHome<'_>, differs: bool, files: BTreeMap<PathBuf, File>, held: &BTreeMap<PathBuf, Vec<u8>>, state: Option<State>) -> Self {
        let timer = transition(JobKey::new(housekeeping(home), home.scope()), files, held, state);
        Self { version: env!("CARGO_PKG_VERSION").to_owned(), differs, timer }
    }

    pub async fn observe(on: Endpoint<'_>, home: EngineHome<'_>, differs: bool) -> Result<Self, SupervisorError> {
        let files = timer(os(on), home)?;
        let job = JobKey::new(housekeeping(home), home.scope());
        let env = (os(on) == Os::Linux).then(|| home.path(Location::Environment { name: &job.name }));
        let (held, timer) = evidence(on, &job, files.keys().map(PathBuf::as_path).chain(env.as_deref())).await?;
        Ok(Self::plan(home, differs, files, &held, timer.map(State::from)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TIMER]

#[must_use]
pub fn housekeeping(home: EngineHome<'_>) -> String { own(&format!("tend.{}", path_digest(&home.path(Location::Data)))) }

pub fn timer(os: Os, home: EngineHome<'_>) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    const EVERY: Duration = Duration::from_secs(NonZero::new(60 * HOUSEKEEPING_MINUTES as u32).unwrap());
    let name = housekeeping(home);
    let (retired, owned) = match os {
        Os::Macos => (
            r#"rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0""#,
            vec![job_path(os, home, &name, Start::Login), home.path(Location::Log { name: &name }), home.path(Location::Directory(Directory::Logs)), home.path(Location::Data)],
        ),
        Os::Linux => (
            r#"systemctl "$1" stop "$0.timer"; systemctl "$1" clean --what=state "$0.timer"; rm -f "$2" "$3" "$4"; exec systemctl "$1" daemon-reload"#,
            iter::chain([PathBuf::from(format!("--{}", home.scope()))], systemd::timer_paths(&folder(os, home), &name)).collect(),
        ),
    };
    let script = format!(r#"test -e "$5" || {{ {retired}; }}; shift 4; exec "$@""#);
    let swept = match home {
        EngineHome::User(home) => vec!["--home".into(), home.to_owned()],
        EngineHome::System => vec!["--system".into()],
    };
    let tended = ["-c".into(), script.into(), name.as_str().into()].into_iter().chain(owned).chain([home.path(Location::Engine { version: env!("CARGO_PKG_VERSION") }), "tend".into()]).chain(swept);
    let command = CommandLine { program: Program::absolute("/bin/sh"), arguments: tended.map(text).collect::<Result<_, _>>()? };
    ScheduledJob { job: JobKey::new(name, home.scope()), schedule: Schedule::Interval(EVERY), command: &command, env: &BTreeMap::new(), cwd: None }.rendered(os, home, true)
}

pub async fn install(home: &Path, executable: &Path, scopes: impl IntoIterator<Item = Scope>) -> Result<Vec<Install>, NEVec<SupervisorError>> {
    let scopes = scopes.into_iter().collect::<BTreeSet<_>>();
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let here = Endpoint::Here(SYSTEM);
    let running = digested(here, Scope::User, executable).await?.ok_or_else(|| SupervisorError::Io(io::Error::new(io::ErrorKind::NotFound, executable.display().to_string())))?;
    let planned = scopes.into_iter().map(async |scope| {
        let home = EngineHome::new(scope, home);
        let held = digested(here, scope, &home.path(Location::Engine { version: env!("CARGO_PKG_VERSION") })).await?;
        Install::observe(here, home, held != Some(running)).await
    });
    future::join_all(planned).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
}

// --- [TRIM]

pub async fn observe(os: Os, home: EngineHome<'_>) -> Result<Held, NEVec<SupervisorError>> {
    let [engine, logs, daemons] = [Directory::Engine, Directory::Logs, Directory::Daemons].map(|directory| home.path(Location::Directory(directory)));
    let supervisor = folder(os, home);
    let filed = |place| named(Endpoint::Here(os), home.scope(), place, RESOURCE_PREFIX);
    let (engines, logged, supervised, manual) = future::join4(entries(&engine), entries(&logs), filed(&supervisor), filed(&daemons)).await;
    let held = Validated::from(engines).map4(Validated::from(logged), Validated::from(supervised), Validated::from(manual), |engines, logged, supervised, manual| {
        let engines = engines.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
        let logged = logged.into_iter().filter(|(_, metadata)| metadata.is_file());
        Held {
            copies: engines.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), home.path(Location::Engine { version })))).collect(),
            jobs: iter::chain(supervised, manual).collect(),
            logs: logged.filter_map(|(path, metadata)| Some((path.file_name()?.to_str()?.to_owned(), metadata.len()))).collect(),
        }
    });
    held.ok()
}

#[must_use]
pub fn plan_trim(os: Os, home: EngineHome<'_>, Held { copies, jobs, logs }: &Held) -> Trim {
    let filed = jobs.iter().filter_map(|(path, bytes)| Some((path, parsed(Kind::of(path)?, bytes)))).collect::<Vec<_>>();
    let complete = filed.iter().all(|(_, job)| job.is_some());
    let words = filed.iter().filter_map(|(_, job)| job.as_ref()).flat_map(|job| &job.words).map(String::as_str).collect::<BTreeSet<_>>();
    let limits = filed.iter().filter_map(|(path, job)| {
        let name = path.file_stem()?.to_str()?;
        [Start::Login, Start::Manual].into_iter().any(|start| **path == job_path(os, home, name, start)).then(|| (name, [job.as_ref().and_then(|job| job.logs)]))
    });
    let limits = grouped::<_, _, Vec<_>>(limits.chain([(SESSION_NAME, [Some(Logs::default())])]))
        .into_iter()
        .map(|(name, policies)| {
            let policy = policies.into_iter().reduce(|kept, next| {
                kept.zip(next).map(|(left, right)| Logs { max_size: left.max_size.max(right.max_size), max_files: left.max_files.max(right.max_files) })
            });
            (name, policy.flatten())
        })
        .collect::<BTreeMap<_, _>>();
    let generations = logs.iter().filter_map(|(file, &length)| {
        let (name, suffix) = file.rsplit_once(".log").filter(|(name, _)| name.starts_with(RESOURCE_PREFIX) || *name == SESSION_NAME)?;
        let number = match suffix.strip_prefix('.') {
            Some(digits) => digits.parse::<NonZero<u32>>().ok().filter(|number| number.to_string() == digits).map(NonZero::get),
            None => suffix.is_empty().then_some(0),
        };
        Some((name, [(number?, (file, length))]))
    });
    let managed = grouped::<_, _, BTreeMap<u32, (&String, u64)>>(generations).into_iter().filter_map(|(name, files)| match limits.get(name) {
        Some(Some(Logs { max_size: Size(bytes), max_files })) => Some((name, files, bytes.get(), max_files.get())),
        None if complete => Some((name, files, u64::MAX, 0)),
        Some(None) | None => None,
    });
    let managed = managed.collect::<Vec<_>>();
    let rotated = managed.iter().filter(|(_, files, limit, _)| files.get(&0).is_some_and(|(_, length)| length > limit)).map(|(name, files, _, count)| {
        let next = files.keys().filter_map(|number| number.checked_add(1)).filter(|number| number < count).filter_map(NonZero::new);
        ((*name).to_owned(), next.collect())
    });
    Trim {
        copies: copies.iter().filter(|(_, copy)| complete && copy.to_str().is_some_and(|program| !words.contains(program))).map(|(version, _)| version.clone()).collect(),
        rotated: rotated.collect(),
        removed: managed.iter().flat_map(|(_, files, _, count)| files.range(count..).map(|(_, (file, _))| (*file).clone())).collect(),
    }
}

pub async fn apply_trim(home: EngineHome<'_>, Trim { copies, rotated, removed }: Trim) -> Result<(), NEVec<SupervisorError>> {
    let [engine, logs] = [Directory::Engine, Directory::Logs].map(|directory| home.path(Location::Directory(directory)));
    let rotated = rotated.into_iter().map(|(name, generations)| (home.path(Location::Log { name: &name }), generations)).collect::<Vec<_>>();
    let trimmed = task::spawn_blocking(move || {
        let copies = copies.into_iter().map(|version| gone(fs_err::remove_dir_all(engine.join(version))));
        let removed = removed.into_iter().map(|file| gone(fs_err::remove_file(logs.join(file))));
        let rotated = rotated.into_iter().map(|(log, generations)| gone(rotate(&log, generations)));
        copies.chain(removed).chain(rotated).map(|step| step.map_err(SupervisorError::from)).collect::<Validated<(), _>>()
    });
    trimmed.await.map_err(io::Error::from).map_err(SupervisorError::from)?.ok()
}

fn rotate(log: &Path, generations: BTreeSet<NonZero<u32>>) -> io::Result<()> {
    let mut live = fs_err::OpenOptions::new().read(generations.contains(&NonZero::<u32>::MIN)).write(true).open(log)?;
    let archive = |number: u32| log.with_added_extension(number.to_string());
    generations.into_iter().rev().map(NonZero::get).try_for_each(|number| match number {
        1 => zirbana_files::replace(&archive(1), live.metadata()?.permissions().mode() & 0o777, &mut live),
        number => gone(fs_err::rename(archive(number - 1), archive(number))),
    })?;
    live.set_len(0)
}

fn gone(removal: io::Result<()>) -> io::Result<()> {
    match removal {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => removal,
    }
}
