use core::num::NonZero;
use std::env;

use nonempty_collections::NEVec;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_document::{Document, Os, SYSTEM, Scope};
use zirbana_drivers::docker::{Docker, changed, guest};
use zirbana_drivers::supervisor::{self, On};
use zirbana_drivers::{DriverError, locked};
use zirbana_executor::{Drivers, carried};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_planner::docker::guest::{Guest, file};
use zirbana_planner::docker::{self, endpoint};
use zirbana_planner::plan::Local;
use zirbana_planner::supervisor::Change;

use super::emit::emitted;
use super::plan::{Mode, Target, local};
use crate::error::{EngineError, Fact, Printed};
use crate::host::{Host, printed, processors, runtime};
use crate::local::{agent, needed};

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Here<'apply> {
    pub(crate) host: &'apply Host,
    pub(crate) sizes: zirbana_document::Docker,
}

impl Drivers for Here<'_> {
    type Docker = Docker;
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
        let copy = kept(EngineHome::new(scope, &self.host.home.home), Own::Engine { version });
        Ok(supervisor::placed(On::Here(SYSTEM), scope, &(copy, env::current_exe()?)).await?)
    }

    async fn supervised(&self, change: &Change) -> Result<(), DriverError> { supervisor::changed(On::Here(SYSTEM), &self.host.home.home, change).await }

    async fn contained(docker: &Docker, change: docker::Change) -> Result<(), NEVec<DriverError>> { Box::pin(changed(docker, change)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn guested(document: &Document, host: &Host, needs: bool) -> Result<(), EngineError> {
    let guarding = matches!(SYSTEM, Os::Macos);
    let _lock = if guarding { Some(locked(kept(EngineHome::User(&host.home.home), Own::GuestLock), fs_err::File::lock).await?) } else { None };
    carried_guest(document, host, needed(document, host, needs).await?.as_ref()).await
}

pub(crate) async fn carried_guest(document: &Document, host: &Host, guest: Option<&Guest>) -> Result<(), EngineError> {
    let Some(changing) = guest.filter(|wanted| !matches!(wanted, Guest::Made { running: true, edits: None })) else { return Ok(()) };
    let removal = agent(host, None).await?;
    zirbana_executor::guested(&Here { host, sizes: document.local.docker }, removal.iter().flatten().next(), changing).await
}

pub(crate) fn run(environment: &Target, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted(&host.home.home)?;
    match environment {
        Target::Local => Ok(()),
        Target::Named(name) if document.environment(name).is_some() => Err(EngineError::Unplaced { environment: name.clone() }),
        Target::Named(name) => Err(EngineError::Absent { environment: name.clone(), held: document.environments.iter().map(|held| held.id.name().clone()).collect() }),
    }?;
    let bound = parallel.map_or_else(processors, Ok)?;
    runtime()?.block_on(async {
        let (Local { guest: _, restarted: _, install, containers, daemons }, reached) = local(&written, &document, host, bound, Mode::Apply).await?;
        let containers = containers.ok_or_else(|| DriverError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(&host.home.home)) })?;
        let rest = Local { guest: None, restarted: Vec::new(), install: Vec::new(), containers, daemons };
        printed(Printed::Plan, rest.to_string().as_bytes())?;
        let Local { guest: _, restarted: _, install: _, containers: stepped, daemons: changing } = rest;
        carried(&Here { host, sizes: document.local.docker }, bound, install, reached.as_ref().map(|docker| (docker, stepped)), &changing).await
    })
}
