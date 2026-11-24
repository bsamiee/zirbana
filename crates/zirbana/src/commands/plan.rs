//! `zirbana plan`: what an apply of `local` would change on this computer, printed as text or as JSON, with nothing changed (decisions 424 and
//! 425).
//!
//! The engine runs the definition, resolves `local`, sees what its Colima guest needs on a Mac, and plans its containers on Docker and its daemons
//! under the supervisor against what each holds. The steps `apply` shares sit here, since an apply is this plan carried out.

use core::num::NonZero;
use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::thread;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use tokio::runtime::{Builder, Runtime};
use zirbana_document::{Container, Daemon, Document, DocumentError, Scope};
use zirbana_drivers::docker::install::accessed;
use zirbana_drivers::docker::{Docker, DriverError, colima, digest, observed, reached};
use zirbana_drivers::supervisor::{self, observed_status};
use zirbana_planner::access::endpoint;
use zirbana_planner::colima::{Guest, Invocation, guest, start};
use zirbana_planner::docker::{Steps, carried, planned, wanted};
use zirbana_planner::plan::Plan;
use zirbana_planner::supervisor::{Change, Own, Rendered, kept, prefixed, property_list, unit};
use zirbana_resolver::{Keep, Os, Resources, resolved};
use zirbana_types::Name;

use super::emit::emitted;
use crate::{EngineError, Operation};

/// The system this engine was built for, which decides its Docker and its supervisor.
pub(crate) const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

/// What a command of `local` reads of this computer: its user's home, whose `.zirbana` is the engine's folder (decision 205), and the `PATH` the
/// engine's helpers run under.
#[derive(Debug, clap::Args)]
pub(crate) struct Host {
    #[arg(long, env = "HOME", hide = true)]
    pub(crate) home: PathBuf,
    #[arg(long, env = "PATH", hide = true)]
    pub(crate) path: OsString,
}

/// `zirbana plan`.
#[derive(Debug, clap::Args)]
pub(crate) struct Options {
    /// Prints the plan as JSON, for a program to read
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    host: Host,
}

/// Plans `local` against this computer and prints the plan.
pub(crate) fn run(Options { json, host }: Options) -> Result<(), EngineError> {
    let (document, Resources { containers, daemons, instances: _ }) = defined()?;
    let plan = runtime()?.block_on(async {
        let guest = match SYSTEM {
            Os::Macos => Some(needed(&document, &host).await?.1),
            Os::Linux => None,
        };
        // A guest that needs a start or a replacement runs no Docker that answers the engine.
        let containers = match guest {
            Some(Guest::Start | Guest::Replace) => None,
            Some(Guest::Unchanged | Guest::Restart) | None => Some(steps(&docker(&host, if json { &["plan", "--json"] } else { &["plan"] }).await?, &document.backend, &containers).await?),
        };
        Ok::<_, EngineError>(Plan { guest, containers, daemons: changes(&host, &document.backend, daemons).await? })
    })?;
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    crate::printed("the plan", text.as_bytes())
}

/// The document the definition in this directory prints, and `local` as the resolver gives it on this computer, its refusals refusing the document.
pub(crate) fn defined() -> Result<(Document, Resources), EngineError> {
    let (_, document) = emitted()?;
    let resources = resolved(&document, SYSTEM).map_err(|refusals| EngineError::Refused(DocumentError::Rules(refusals)))?;
    Ok((document, resources))
}

/// A runtime on this thread alone, since each command awaits one thing after another and fans out within a stream alone.
pub(crate) fn runtime() -> Result<Runtime, EngineError> { Builder::new_current_thread().enable_all().build().map_err(|source| EngineError::Io { operation: Operation::Start("a runtime"), source }) }

/// This computer's processors, which size the guest and bound an apply's changes at once (decisions 207 and 407).
pub(crate) fn processors() -> Result<NonZero<usize>, EngineError> { thread::available_parallelism().map_err(|source| EngineError::Io { operation: Operation::Count, source }) }

/// The engine's folder of user scope (decision 205).
pub(crate) fn folder(host: &Host) -> PathBuf { kept(Scope::User, &host.home, Own::Folder) }

/// What the engine's guest needs for the size `docker` of `local` states, beside the `colima start` that carries it out, on this Mac's
/// processors and memory (decisions 207, 208, 210, and 429).
pub(crate) async fn needed(document: &Document, host: &Host) -> Result<(Invocation, Guest), EngineError> {
    let sizes = document.local.as_ref().map_or_default(|local| local.docker);
    let memory = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(|source| EngineError::Memory(Some(source)))?.total_memory();
    let invocation = start(&sizes, processors()?, NonZero::new(memory).ok_or(EngineError::Memory(None))?, &host.home);
    let observed = colima::observed(&invocation, &folder(host), &host.path).await?;
    let needed = guest(&sizes, &observed)?;
    Ok((invocation, needed))
}

/// Docker of this computer: the guest's on a Mac, and the system's daemon on Linux, installed where absent, which runs this command again in its
/// place under group `docker`, with its `arguments` after the engine, where its socket refuses this process (decisions 203, 204, and 396).
pub(crate) async fn docker(host: &Host, arguments: &[&str]) -> Result<Docker, EngineError> {
    let socket = endpoint(SYSTEM, &folder(host));
    if matches!(SYSTEM, Os::Linux)
        && let Some(mut again) = accessed(&socket, arguments).await?
    {
        return Err(EngineError::Io { operation: Operation::Regroup, source: again.exec() });
    }
    Ok(reached(&socket).map_err(DriverError::from)?)
}

/// The steps that bring a backend's containers on Docker to those resolved, each image's digest read and each expiring container's deadline
/// carried at this instant (decisions 217, 226, and 432).
pub(crate) async fn steps(docker: &Docker, backend: &Name, containers: &[Container<Keep>]) -> Result<Steps, EngineError> {
    let (held, networks, listed) = observed(docker, backend).await?;
    let now = Timestamp::now();
    let wanted = stream::iter(containers)
        .then(async |container| {
            let deadline = carried(backend, container, &held, now)?;
            Ok::<_, EngineError>(wanted(backend, container, SYSTEM, &digest(docker, &container.image).await?, deadline)?)
        })
        .try_collect::<Vec<_>>()
        .await?;
    planned(backend, &wanted, &held, &networks, &listed).map_err(EngineError::Held)
}

/// The changes that bring a backend's daemons of `local` under this computer's supervisor to those resolved, from the files and jobs it holds
/// (decision 235).
pub(crate) async fn changes(host: &Host, backend: &Name, daemons: Vec<Daemon<Keep, Scope>>) -> Result<Vec<Change>, EngineError> {
    let local = Name::try_new("local").map_err(|refusal| EngineError::Refused(DocumentError::Rules(NEVec::new(refusal))))?;
    let home: &Path = &host.home;
    let (held, loaded) = supervisor::observed(SYSTEM, home, backend, &local).await?;
    let wanted = stream::iter(daemons)
        .then(async |daemon| {
            let status = observed_status(SYSTEM, daemon.scope, &format!("{}{}", prefixed(backend, &local), daemon.id.name)).await?;
            let rendered = match SYSTEM {
                Os::Macos => Rendered::Launchd(property_list(backend, &local, &daemon, home).map_err(|source| EngineError::Io { operation: Operation::Render, source })?),
                Os::Linux => Rendered::Systemd(unit(backend, &local, &daemon, home)),
            };
            Ok::<_, EngineError>((daemon, rendered, status))
        })
        .try_collect::<Vec<_>>()
        .await?;
    Ok(zirbana_planner::supervisor::planned(backend, &local, home, &wanted, &held, &loaded))
}
