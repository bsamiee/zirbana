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
use std::collections::BTreeSet;
use std::env;

use nonempty_collections::NEVec;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_document::{DockerStart, Document, Scope};
use zirbana_drivers::docker::{Docker, DriverError, changed, guest};
use zirbana_drivers::supervisor::{self, On};
use zirbana_executor::{Drivers, carried};
use zirbana_planner::access::endpoint;
use zirbana_planner::docker::{self, Steps};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::guest::{Guest, agent, file};
use zirbana_planner::plan::Plan;
use zirbana_planner::supervisor::{Act, Change, located, own, path};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Name, Os};

use super::emit::emitted;
use super::plan::{changes, docker, folder, install, named, needed, steps};
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

/// This computer's drivers, through which the executor carries out a plan of `local`: the guest at the size `docker` of `local` states, the
/// engine's own copy and its supervisor under the user's home, and its Docker, none before the guest answers or where no container wants it.
struct Here<'apply> {
    host: &'apply Host,
    sizes: zirbana_document::Docker,
    docker: Option<Docker>,
}

impl Drivers for Here<'_> {
    type Error = EngineError;
    type Fault = DriverError;

    /// The guest's file at its size, every processor of this computer and half its memory unless stated, with Docker's install script fetched
    /// at its pin (decisions 206 and 207).
    async fn guest(&self, guest: &Guest) -> Result<(), EngineError> {
        let folder = folder(self.host);
        let unread = |source| EngineError::System { operation: Operation::Memory, source };
        let memory = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(|source| unread(Some(source)))?.total_memory();
        let (processors, memory) = (processors()?, NonZero::new(memory).ok_or_else(|| unread(None))?);
        let script = guest::prepared(&folder).await?;
        Ok(guest::carried(guest, &file(&self.sizes, processors, memory, &script), &folder, &self.host.path).await?)
    }

    async fn copied(&self, version: &str) -> Result<(), EngineError> {
        let copy = kept(Scope::User, &self.host.home.home, Own::Engine { version });
        Ok(supervisor::placed(On::Here, false, Some(&(copy, env::current_exe()?))).await?)
    }

    async fn supervised(&self, change: &Change) -> Result<(), EngineError> { Ok(supervisor::changed(On::Here, SYSTEM, &self.host.home.home, change).await?) }

    /// A change of Docker's, where no Docker was reached planning none.
    async fn contained(&self, change: docker::Change) -> Result<(), NEVec<DriverError>> {
        match &self.docker {
            Some(docker) => Box::pin(changed(docker, change)).await,
            None => Ok(()),
        }
    }
}

/// The engine's guest on a Mac carried out through this computer's drivers, with what it needed and the lock the caller holds while it works on
/// the guest's Docker, none on Linux.
///
/// The guest takes the size `docker` of `local` states for a command that `needs` Docker or not, under the lock of `lima/start.lock` (decisions
/// 206 and 415), each container a restart of the running guest stops named before it stops (decision 515), and the agent of `start: 'login'`
/// booted out before its step, which the daemons' plan loads again (decision 440).
pub(crate) async fn guested(document: &Document, host: &Host, needs: bool) -> Result<(Option<Guest>, Vec<String>, Option<fs_err::File>), EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok((None, Vec::new(), None));
    }
    let here = Here { host, sizes: document.local.as_ref().map_or_default(|local| local.docker), docker: None };
    let lock = guest::locked(&folder(host)).await.map_err(|source| EngineError::Io { operation: Operation::Lock("lima/start.lock"), source })?;
    let needed = needed(document, host, needs).await?;
    let restarted = match &needed {
        Some(Guest::Made { running: true, edits: Some(_) }) => guest::running(&docker(host).await?).await?,
        Some(Guest::Make | Guest::Made { running: _, edits: _ }) | None => Vec::new(),
    };
    if let Some(changing) = needed.as_ref().filter(|needed| !matches!(needed, Guest::Made { running: true, edits: None })) {
        let login = (here.sizes.start == Some(DockerStart::Login)).then(|| agent(&host.home.home)).transpose();
        let login = login.map_err(|source| EngineError::Io { operation: Operation::Render, source })?;
        let agent = login.map(|daemon| Change { name: own(daemon.id.name.as_ref()), scope: Scope::User, act: Act::Remove(BTreeSet::new()), upload: None, ready: None });
        zirbana_executor::guested(&here, agent.as_ref(), changing).await?;
    }
    Ok((needed, restarted, Some(lock)))
}

/// Carries out the plan of `local` on this computer, with at most `parallel` changes of its containers at once.
///
/// Each daemon's program is found on this computer before any step, so a program it lacks is refused with nothing changed (decision 419). On a
/// Mac the guest is carried out under the lock of `lima/start.lock`, held until the apply ends (decision 415), with each container a restart of
/// the running guest stops named before it stops (decision 515), and the agent of `start: 'login'` booted out before it (decision 440).
pub(crate) fn run(environment: &Name, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted()?;
    if named(&document, environment)?.is_some() {
        return Err(EngineError::Unplaced { environment: environment.clone() });
    }
    let Resources { containers: resolved, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let bound = parallel.map_or_else(processors, Ok)?;
    runtime()?.block_on(async {
        let found = supervisor::found(On::Here, path(SYSTEM), &stated).await?;
        let supervised = located(stated, &found).map_err(|refusals| written.refused(refusals))?;
        let (guest, restarted, _lock) = guested(&document, host, !resolved.is_empty()).await?;
        // Docker is reached where a container wants it or where it runs, to remove what the backend holds there, and is installed for a container
        // alone; run again under group `docker`, the command keeps every argument it was given.
        let reach = match SYSTEM {
            Os::Macos => guest.is_some(),
            Os::Linux => !resolved.is_empty() || fs_err::tokio::try_exists(endpoint(SYSTEM, &folder(host))).await?,
        };
        let docker = if reach { Some(docker(host).await?) } else { None };
        let containers = match &docker {
            Some(docker) => steps(docker, &document.backend, &resolved, &[], bound).await?,
            None => Steps::default(),
        };
        let (install, daemons) = (install(host).await?, changes(host, &document, environment, &supervised).await?);
        let plan = Plan::Local { guest, restarted, install, containers: Some(containers), daemons };
        crate::printed("the plan", plan.to_string().as_bytes())?;
        // The plan printed is the plan carried out, the guest's change already made.
        let Plan::Local { guest: _, restarted: _, install: installing, containers: Some(stepped), daemons: changing } = plan else { return Ok(()) };
        let here = Here { host, sizes: document.local.as_ref().map_or_default(|local| local.docker), docker };
        carried(&here, bound, installing, stepped, &changing).await
    })
}
