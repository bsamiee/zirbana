//! `zirbana plan [environment]`: what an apply of an environment would change, printed as text or as JSON, with nothing changed (decisions 424,
//! 425, and 490).
//!
//! Of `local`, the engine runs the definition, resolves `local`, sees what it installs of itself and what its guest needs on a Mac, and
//! plans its containers on Docker and its daemons under the supervisor against what each holds. Of a named environment, it places that environment and prints what runs on which
//! machine, since no driver reaches a machine before the machine step. The steps `apply` shares sit here, since an apply is this plan carried out.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::thread;

use bollard_stubs::models::ContainerCreateBody;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::runtime::{Builder, Runtime};
use zirbana_document::{Container, Daemon, DockerStart, Document, DocumentError, Environment, Scope};
use zirbana_drivers::docker::install::accessed;
use zirbana_drivers::docker::{Docker, DriverError, digest, guest, observed, reached};
use zirbana_drivers::supervisor::{self, timed};
use zirbana_drivers::tend::{contents, current};
use zirbana_planner::access::endpoint;
use zirbana_planner::docker::{Steps, carried, planned, wanted};
use zirbana_planner::guest::{Guest, agent};
use zirbana_planner::plan::{Install, Plan, installed};
use zirbana_planner::supervisor::{Change, OWN, Own, Status, TEND, kept, located, own, prefixed, timer};
use zirbana_resolver::{Keep, Resources, placed, resolved};
use zirbana_types::{Name, Os, Refusal};

use super::emit::emitted;
use crate::{EngineError, Host, Operation};

/// The system this engine was built for, which decides its Docker and its supervisor.
pub(crate) const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

/// Plans an environment and prints the plan.
pub(crate) fn run(environment: &Name, json: bool, host: &Host) -> Result<(), EngineError> {
    let (_, document) = emitted()?;
    let again: &[&str] = if json { &["plan", "local", "--json"] } else { &["plan", "local"] };
    let bound = processors()?;
    let plan = if let Some(named) = named(&document, environment)? {
        Plan::Placed(placed(&document, named).map_err(refused)?)
    } else {
        let Resources { containers, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(refused)?;
        runtime()?.block_on(async {
            let found = supervisor::found(SYSTEM, &stated).await?;
            let supervised = located(stated, &found).map_err(refused)?;
            let guest = match SYSTEM {
                Os::Macos => Some(needed(&document, host).await?),
                Os::Linux => None,
            };
            // Docker answers where the guest runs, or on Linux where its socket is, since a plan installs and starts nothing, and a backend of no
            // container plans nothing on a Docker that does not answer, which `apply` then leaves as it is (decision 208).
            let answers = match &guest {
                Some(Guest::Make | Guest::Start | Guest::Restart { running: false, edits: _ }) => false,
                Some(Guest::Unchanged | Guest::Restart { running: true, edits: _ }) => true,
                None => fs_err::tokio::try_exists(endpoint(SYSTEM, &folder(host))).await?,
            };
            let docker = if answers { Some(docker(host, again).await?) } else { None };
            // Each container a planned restart of a running guest stops, named before `apply` stops it (decision 515).
            let restarted = match (&guest, &docker) {
                (Some(Guest::Restart { running: true, edits: _ }), Some(docker)) => guest::running(docker).await?,
                (Some(Guest::Make | Guest::Start | Guest::Unchanged | Guest::Restart { running: _, edits: _ }) | None, _) => Vec::new(),
            };
            let steps = match (&docker, containers.is_empty()) {
                (Some(docker), _) => Some(steps(docker, &document.backend, &containers, bound).await?),
                (None, true) => Some(Steps::default()),
                (None, false) => None,
            };
            let guest = guest.filter(|guest| {
                !containers.is_empty()
                    || match guest {
                        Guest::Make | Guest::Start => false,
                        Guest::Unchanged | Guest::Restart { running: _, edits: _ } => true,
                    }
            });
            let (install, daemons) = (install(host).await?, changes(host, &document, environment, supervised).await?);
            Ok::<_, EngineError>(Plan::Local { guest, restarted, install, containers: steps, daemons })
        })?
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    crate::printed("the plan", text.as_bytes())
}

/// The named environment of the document a command names, none for `local`, and a refusal naming every environment it holds where it holds none
/// of that name.
pub(crate) fn named<'document>(document: &'document Document, environment: &Name) -> Result<Option<&'document Environment>, EngineError> {
    match environment.as_ref() {
        "local" => Ok(None),
        _ => document
            .environments
            .iter()
            .find(|held| held.id.name == *environment)
            .map(Some)
            .ok_or_else(|| EngineError::Absent { environment: environment.clone(), held: document.environments.iter().map(|held| held.id.name.clone()).collect() }),
    }
}

/// The resolver's refusals of a document as the engine's refusal of it, which names no line, since no path of the document holds a relation.
pub(crate) const fn refused(refusals: NEVec<Refusal>) -> EngineError { EngineError::Refused { source: DocumentError::Rules(refusals), written: None } }

/// A runtime on this thread alone, since each command awaits one thing after another and fans out within a stream alone.
pub(crate) fn runtime() -> Result<Runtime, EngineError> { Builder::new_current_thread().enable_all().build().map_err(|source| EngineError::Io { operation: Operation::Start("a runtime"), source }) }

/// This computer's processors, which size the guest and bound an apply's changes and a sweep's calls at once (decisions 207 and 407).
pub(crate) fn processors() -> Result<NonZero<usize>, EngineError> { thread::available_parallelism().map_err(|source| EngineError::Io { operation: Operation::Count, source }) }

/// The engine's folder of user scope (decision 205).
pub(crate) fn folder(host: &Host) -> PathBuf { kept(Scope::User, &host.home.home, Own::Folder) }

/// What the engine's guest needs for the size `docker` of `local` states and the release the engine pins, for the user's home read through its
/// links (decisions 205, 208, 210, and 429).
pub(crate) async fn needed(document: &Document, host: &Host) -> Result<Guest, EngineError> {
    let home = fs_err::tokio::canonicalize(&host.home.home).await?;
    let observed = guest::observed(&folder(host), &host.path).await?;
    Ok(zirbana_planner::guest::guest(&document.local.as_ref().map_or_default(|local| local.docker), &home, &observed)?)
}

/// Docker of this computer: the guest's on a Mac, and the system's daemon on Linux, installed where absent, which runs this command again in its
/// place under group `docker`, with its `arguments` after the engine and its home and `PATH`, where its socket refuses this process (decisions
/// 203, 204, and 396).
pub(crate) async fn docker(host: &Host, arguments: &[&str]) -> Result<Docker, EngineError> {
    let socket = endpoint(SYSTEM, &folder(host));
    let again = arguments.iter().map(OsStr::new).chain([OsStr::new("--home"), host.home.home.as_os_str(), OsStr::new("--path"), &host.path]);
    if matches!(SYSTEM, Os::Linux)
        && let Some(mut again) = accessed(&socket, again).await?
    {
        return Err(EngineError::Io { operation: Operation::Regroup, source: again.exec() });
    }
    Ok(reached(&socket).map_err(DriverError::from)?)
}

/// The steps that bring a backend's containers on Docker to those resolved, each image's digest read and each expiring container's deadline
/// carried at this instant, at most `bound` digests read at once (decisions 217, 226, and 432).
pub(crate) async fn steps(docker: &Docker, backend: &Name, containers: &[Container<Keep>], bound: NonZero<usize>) -> Result<Steps, EngineError> {
    let (held, networks, listed) = observed(docker, backend).await?;
    let now = Timestamp::now();
    let wanted = stream::iter(containers)
        .map(async |container| {
            let deadline = carried(backend, container, &held, now)?;
            Ok::<_, EngineError>(wanted(backend, container, ContainerCreateBody::default(), SYSTEM, &digest(docker, &container.image).await?, deadline)?)
        })
        .buffered(bound.get())
        .try_collect::<Vec<_>>()
        .await?;
    planned(backend, &wanted, &[], &held, &networks, &listed, &BTreeSet::new()).map_err(EngineError::Held)
}

/// What `apply` of `local` installs of this engine under the user's home, against the copy and the timer's files this computer holds and whether
/// its supervisor loaded the timer (decision 488).
pub(crate) async fn install(host: &Host) -> Result<Install, EngineError> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let home = &host.home.home;
    let differs = !current(&std::env::current_exe()?, &kept(Scope::User, home, Own::Engine { version: VERSION })).await?;
    let files = timer(SYSTEM, Scope::User, home, VERSION).map_err(|source| EngineError::Io { operation: Operation::Render, source })?;
    let held = contents(files.keys().map(PathBuf::as_path)).await?;
    Ok(installed(VERSION, differs, files, &held, timed(SYSTEM, Scope::User, &own(TEND)).await?))
}

/// The changes that bring a backend's daemons of `local` under this computer's supervisor to those resolved, each program from `/` as [`located`]
/// gives it, from the files and jobs it holds (decision 235), and on a Mac the change of the guest's agent, wanted where `docker` of `local`
/// states `start: 'login'` (decision 209).
pub(crate) async fn changes(host: &Host, document: &Document, local: &Name, daemons: Vec<Daemon<Keep, Scope>>) -> Result<Vec<Change>, EngineError> {
    let render = |source| EngineError::Io { operation: Operation::Render, source };
    let (held, loaded) = supervisor::observed(SYSTEM, &host.home.home, &document.backend, local, &daemons).await?;
    let mut changes = zirbana_planner::supervisor::planned(SYSTEM, &prefixed(&document.backend, local), &host.home.home, &daemons, &held, &loaded).map_err(render)?;
    if matches!(SYSTEM, Os::Macos) {
        let daemon = agent(&host.home.home).map_err(render)?;
        let name = own(daemon.id.name.as_ref());
        let written = contents([zirbana_planner::supervisor::folder(SYSTEM, Scope::User, &host.home.home).join(format!("{name}.plist")).as_path()]).await?;
        let running = match supervisor::observed_status(SYSTEM, Scope::User, &name).await? {
            Status::Unloaded => BTreeMap::new(),
            status @ (Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ }) => BTreeMap::from([((name, Scope::User), status)]),
        };
        let wanted = document.local.as_ref().is_some_and(|stated| stated.docker.start == Some(DockerStart::Login)).then_some(daemon);
        changes.extend(zirbana_planner::supervisor::planned(SYSTEM, OWN, &host.home.home, wanted.as_slice(), &written, &running).map_err(render)?);
    }
    Ok(changes)
}
