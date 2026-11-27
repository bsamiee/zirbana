use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::env;

use nonempty_collections::NEVec;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_document::Document;
use zirbana_drivers::docker::{Docker, changed, guest, observed};
use zirbana_drivers::supervisor::{self, On, observed_status};
use zirbana_drivers::{DriverError, locked};
use zirbana_executor::{Drivers, carried};
use zirbana_planner::docker::guest::{Guest, file};
use zirbana_planner::docker::{self, Steps, endpoint};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::plan::Local;
use zirbana_planner::supervisor::{Act, Change, Status, located, own, path};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Kind, Name, Os, Scope, Subject, reserved};

use super::emit::emitted;
use super::tend::tended;
use crate::error::{EngineError, Fact};
use crate::host::{Host, SYSTEM, printed, processors, runtime};
use crate::local::{agent, changes, docker, install, needed, steps};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Here<'apply> {
    pub(crate) host: &'apply Host,
    pub(crate) sizes: zirbana_document::Docker,
    pub(crate) docker: Option<Docker>,
}

impl Drivers for Here<'_> {
    type Error = EngineError;
    type Fault = DriverError;

    async fn guest(&self, guest: &Guest) -> Result<(), EngineError> {
        let home = &self.host.home.home;
        let unread = |source| EngineError::System { fact: Fact::Memory, source };
        let memory = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(|source| unread(Some(source)))?.total_memory();
        let (processors, memory) = (processors()?, NonZero::new(memory).ok_or_else(|| unread(None))?);
        let script = guest::prepared(home).await?;
        Ok(guest::carried(guest, &file(&self.sizes, processors, memory, &script), home, &self.host.path).await?)
    }

    async fn copied(&self, version: &str, scope: Scope) -> Result<(), EngineError> {
        let copy = kept(scope, &self.host.home.home, Own::Engine { version });
        Ok(supervisor::placed(On::Here(SYSTEM), scope, &(copy, env::current_exe()?)).await?)
    }

    async fn supervised(&self, change: &Change) -> Result<(), EngineError> { Ok(supervisor::changed(On::Here(SYSTEM), &self.host.home.home, change).await?) }

    async fn contained(&self, change: docker::Change) -> Result<(), NEVec<DriverError>> {
        match &self.docker {
            Some(docker) => Box::pin(changed(docker, change)).await,
            None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn guested(document: &Document, host: &Host, needs: bool) -> Result<(Option<Guest>, Vec<String>, Option<fs_err::File>), EngineError> {
    let (guest, restarted, lock) = planned(document, host, needs).await?;
    carried_guest(&Here { host, sizes: document.local.docker, docker: None }, guest.as_ref()).await?;
    Ok((guest, restarted, lock))
}

pub(crate) fn run(environment: &Name, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted(&host.home.home)?;
    let local = reserved(Kind::Environment).is_some_and(|word| environment.as_ref() == word);
    match (local, document.environment(environment)) {
        (true, _) => Ok(()),
        (false, Some(_)) => Err(EngineError::Unplaced { environment: environment.clone() }),
        (false, None) => Err(EngineError::Absent { environment: environment.clone(), held: document.environments.iter().map(|held| held.id.name.clone()).collect() }),
    }?;
    let refused = |refusals| written.refused(None, refusals);
    let Resources { containers: resolved, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(refused)?;
    let bound = parallel.map_or_else(processors, Ok)?;
    runtime()?.block_on(async {
        let found = supervisor::found(On::Here(SYSTEM), path(SYSTEM), &stated).await?;
        let supervised = located(stated, &found, &Subject::Local).map_err(refused)?;
        let installs = install(host, &supervised).await?;
        tended(&host.home.home, bound).await;
        let (wanted, restarted, _lock) = planned(&document, host, !resolved.is_empty()).await?;
        let opening = Local { guest: wanted, restarted, install: installs, containers: Steps::default(), daemons: Vec::new() };
        printed("the plan", opening.to_string().as_bytes())?;
        let Local { guest, restarted: _, install, containers: _, daemons: _ } = opening;
        carried_guest(&Here { host, sizes: document.local.docker, docker: None }, guest.as_ref()).await?;
        let reach = match SYSTEM {
            Os::Macos => guest.is_some(),
            Os::Linux => !resolved.is_empty() || fs_err::tokio::try_exists(endpoint(SYSTEM, &host.home.home)).await?,
        };
        let reached = if reach { docker(host).await? } else { None };
        let containers = match (&reached, resolved.is_empty()) {
            (Some((docker, daemon)), _) => {
                let held = observed(docker, &document.backend, bound).await?;
                steps(host, &document.backend, &resolved, &[], &held, daemon.gateway, bound).await?
            }
            (None, true) => Steps::default(),
            (None, false) => return Err(DriverError::Stopped { socket: endpoint(SYSTEM, &host.home.home) }.into()),
        };
        let daemons = iter::chain(changes(refused, host, &document, environment, &supervised).await?, agent(host, &document).await?).collect();
        let rest = Local { guest: None, restarted: Vec::new(), install: Vec::new(), containers, daemons };
        printed("the plan", rest.to_string().as_bytes())?;
        let Local { guest: _, restarted: _, install: _, containers: stepped, daemons: changing } = rest;
        let here = Here { host, sizes: document.local.docker, docker: reached.map(|(docker, _)| docker) };
        carried(&here, bound, install, stepped, &changing).await
    })
}

async fn planned(document: &Document, host: &Host, needs: bool) -> Result<(Option<Guest>, Vec<String>, Option<fs_err::File>), EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok((None, Vec::new(), None));
    }
    let lock = locked(kept(Scope::User, &host.home.home, Own::GuestLock)).await?;
    let needed = needed(document, host, needs).await?;
    let restarting = matches!(needed, Some(Guest::Made { running: true, edits: Some(_) }));
    let reached = if restarting { docker(host).await? } else { None };
    let restarted = match reached {
        Some((docker, _)) => guest::running(&docker).await?,
        None => Vec::new(),
    };
    Ok((needed, restarted, Some(lock)))
}

async fn carried_guest(here: &Here<'_>, guest: Option<&Guest>) -> Result<(), EngineError> {
    let Some(changing) = guest.filter(|wanted| !matches!(wanted, Guest::Made { running: true, edits: None })) else { return Ok(()) };
    let name = own(docker::guest::agent(&here.host.home.home)?.id.name.as_ref());
    let booted = match observed_status(On::Here(SYSTEM), Scope::User, &name).await? {
        Status::Unloaded => None,
        Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } =>
            Some(Change { name, scope: Scope::User, act: Act::Remove(BTreeSet::new()), upload: None, ready: None }),
    };
    zirbana_executor::guested(here, booted.as_ref(), changing).await
}
