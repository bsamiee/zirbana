//! `zirbana apply [environment]`: makes `local` on this computer match the definition in this directory, printing its plan before carrying it out,
//! and refuses a named environment, whose machines no driver reaches before the machine step (decisions 490 and 491).
//!
//! Each daemon's program is found on this computer before any step (decision 419). On a Mac the engine's guest is then carried out under the
//! lock of `lima/start.lock` (decision 415), Lima's home made and `limactl` and Docker's install script put at their pins before any step
//! (decision 206), since its Docker answers only once it runs. Under the agent of `start: 'login'` the agent is booted out before a step of the
//! guest and loaded again by the daemons' plan (decision 440). The containers and daemons are then planned against what Docker and the
//! supervisor hold, the engine's own copy is written where it differs from this engine and the `tend` timer that runs it loaded where its files
//! differ (decision 488), the containers carried out by the executor under the bound `--parallel` states or this computer's processors
//! (decisions 399 and 407), and the daemons in their plan's order.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_document::{DockerStart, Document, Scope};
use zirbana_drivers::docker::{changed, guest};
use zirbana_drivers::supervisor::{self, On};
use zirbana_drivers::tend::copied;
use zirbana_executor::applied;
use zirbana_planner::access::endpoint;
use zirbana_planner::docker::Steps;
use zirbana_planner::guest::{Guest, agent, file};
use zirbana_planner::plan::{Install, Plan};
use zirbana_planner::supervisor::{Act, Change, Own, kept, located, own, path, prefixed};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Name, Os};

use super::emit::emitted;
use super::plan::{SYSTEM, changes, docker, folder, install, named, needed, processors, runtime, steps};
use crate::{EngineError, Host, Operation};

/// Carries out the plan of `local` on this computer, with at most `parallel` changes of its containers at once.
///
/// Each daemon's program is found on this computer before any step, so a program it lacks is refused with nothing changed (decision 419).
pub(crate) fn run(environment: &Name, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted()?;
    if named(&document, environment)?.is_some() {
        return Err(EngineError::Unplaced { environment: environment.clone() });
    }
    let Resources { containers: resolved, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let bound = parallel.map_or_else(processors, Ok)?;
    runtime()?.block_on(async {
        let found = supervisor::found(path(SYSTEM), &stated).await?;
        let supervised = located(stated, &found).map_err(|refusals| written.refused(refusals))?;
        let folder = folder(host);
        let (guest, restarted, _held) = guested(&document, host, !resolved.is_empty()).await?;
        // Docker is reached where a container wants it or where it runs, to remove what the backend holds there, and is installed for a container
        // alone; run again under group `docker`, the command keeps every argument it was given.
        let reach = match SYSTEM {
            Os::Macos => guest.is_some(),
            Os::Linux => !resolved.is_empty() || fs_err::tokio::try_exists(endpoint(SYSTEM, &folder)).await?,
        };
        let docker = if reach { Some(docker(host).await?) } else { None };
        let planned = match &docker {
            Some(docker) => steps(docker, &document.backend, &resolved, &[], bound).await?,
            None => Steps::default(),
        };
        let prefix = prefixed(&document.backend, environment);
        let probes = supervised.iter().filter_map(|daemon| daemon.keep.ready.clone().map(|ready| (format!("{prefix}{}", daemon.id.name), ready))).collect::<BTreeMap<_, _>>();
        let (install, changes) = (install(host).await?, changes(host, &document, environment, supervised).await?);
        let plan = Plan::Local { guest, restarted, install, containers: Some(planned), daemons: changes };
        crate::printed("the plan", plan.to_string().as_bytes())?;
        // A plan of `local` carries out the engine's install, its containers, then its daemons, each daemon's change logged as it ends.
        let Plan::Local { guest: _, restarted: _, install: Install { version, differs, timer }, containers, daemons } = plan else { return Ok(()) };
        if differs {
            copied(&std::env::current_exe()?, &kept(Scope::User, &host.home.home, Own::Engine { version: &version })).await?;
        }
        supervisor::changed(On::Here, SYSTEM, &host.home.home, &timer).await?;
        tracing::info!(version, "installed the engine's own copy and its timer");
        if let (Some(docker), Some(containers)) = (&docker, containers) {
            applied(async |change| Box::pin(changed(docker, change)).await, bound, containers).await.map_err(EngineError::Docker)?;
            tracing::info!(bound, "carried out the containers' steps");
        }
        for change in &daemons {
            supervisor::changed(On::Here, SYSTEM, &host.home.home, change).await?;
            // A daemon the engine loaded is ready once its probe passes (decision 225).
            match &change.act {
                Act::Load(_) | Act::Reload(_) => supervisor::answered(&change.name, probes.get(&change.name)).await?,
                Act::Write(_) | Act::Unchanged | Act::Remove(_) => {}
            }
            tracing::info!(daemon = change.name, "changed");
        }
        Ok(())
    })
}

/// The engine's guest on a Mac carried out under the lock of `lima/start.lock` for a command that `needs` Docker or not, with each container a
/// restart of the running guest stops, named before the guest stops, and the lock, held while the command works on the guest's Docker; none on
/// Linux (decisions 206, 415, 440, and 515).
///
/// Under the agent of `start: 'login'` the agent is booted out before a step of the guest, and the daemons' plan loads it again (decision 440).
pub(crate) async fn guested(document: &Document, host: &Host, needs: bool) -> Result<(Option<Guest>, Vec<String>, Option<fs_err::File>), EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok((None, Vec::new(), None));
    }
    let folder = folder(host);
    let sizes = document.local.as_ref().map_or_default(|local| local.docker);
    let held = guest::locked(&folder).await.map_err(|source| EngineError::Io { operation: Operation::Lock("lima/start.lock"), source })?;
    let needed = needed(document, host, needs).await?;
    let restarted = match &needed {
        Some(Guest::Made { running: true, edits: Some(_) }) => guest::running(&docker(host).await?).await?,
        Some(Guest::Make | Guest::Made { running: _, edits: _ }) | None => Vec::new(),
    };
    let changing = needed.as_ref().filter(|needed| !matches!(needed, Guest::Made { running: true, edits: None }));
    if changing.is_some() && sizes.start == Some(DockerStart::Login) {
        let name = own(agent(&host.home.home).map_err(|source| EngineError::Io { operation: Operation::Render, source })?.id.name.as_ref());
        supervisor::changed(On::Here, SYSTEM, &host.home.home, &Change { name, scope: Scope::User, act: Act::Remove(BTreeSet::new()), upload: None }).await?;
    }
    if let Some(changing) = changing {
        let unread = |source| EngineError::System { operation: Operation::Memory, source };
        let memory = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(|source| unread(Some(source)))?.total_memory();
        let (processors, memory) = (processors()?, NonZero::new(memory).ok_or_else(|| unread(None))?);
        let script = guest::prepared(&folder).await?;
        guest::carried(changing, &file(&sizes, processors, memory, &script), &folder, &host.path).await?;
    }
    Ok((needed, restarted, Some(held)))
}
