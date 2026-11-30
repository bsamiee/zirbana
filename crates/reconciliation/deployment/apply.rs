use core::num::NonZero;
use std::env;

use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_docker::{Docker, DockerError, Guest, changed, endpoint, file, prepared};
use zirbana_document::{Document, Os, SYSTEM, Scope};
use zirbana_image::{Image, acquire};
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_supervisor::{Change, Endpoint};

use crate::host::{Host, Run, locked, printed, processors};
use crate::plan::{Mode, Target, agent, local, needed};
use crate::report::Local;
use crate::walk::{Drivers, carried};
use crate::{DeploymentError, DriverError, Fact, Printed};

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Here<'apply> {
    pub(crate) host: &'apply Host,
    pub(crate) sizes: zirbana_document::Docker,
}

impl Drivers for Here<'_> {
    type Docker = Docker;
    type Error = DeploymentError;
    type Fault = DriverError;

    async fn guest(&self, guest: &Guest) -> Result<(), DeploymentError> {
        let home = &self.host.home;
        let unread = |source| DeploymentError::System { fact: Fact::Memory, source };
        let memory = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(|source| unread(Some(source)))?.total_memory();
        let (processors, memory) = (processors()?, NonZero::new(memory).ok_or_else(|| unread(None))?);
        let script = prepared(home).await?;
        Ok(zirbana_docker::carried(guest, &file(&self.sizes, processors, memory, &script), home, &self.host.path).await?)
    }

    async fn copied(&self, version: &str, scope: Scope) -> Result<(), DeploymentError> {
        let copy = kept(EngineHome::new(scope, &self.host.home), Own::Engine { version });
        Ok(zirbana_supervisor::placed(Endpoint::Here(SYSTEM), scope, &(copy, env::current_exe()?)).await?)
    }

    async fn supervised(&self, change: &Change) -> Result<(), DriverError> { Ok(zirbana_supervisor::changed(Endpoint::Here(SYSTEM), &self.host.home, change).await?) }

    async fn acquired(docker: &Docker, image: Image) -> Result<(), NEVec<DriverError>> {
        acquire(docker, &image).await.map_err(|failures| failures.into_nonempty_iter().map(DriverError::from).collect())
    }

    async fn contained(docker: &Docker, change: zirbana_docker::Change) -> Result<(), NEVec<DriverError>> {
        Box::pin(changed(docker, change)).await.map_err(|failures| failures.into_nonempty_iter().map(DriverError::from).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn guested(document: &Document, host: &Host, needs: bool) -> Result<(), DeploymentError> {
    let guarding = matches!(SYSTEM, Os::Macos);
    let _lock = if guarding { Some(locked(kept(EngineHome::User(&host.home), Own::GuestLock), fs_err::File::lock).await?) } else { None };
    carried_guest(document, host, needed(document, host, needs).await?.as_ref()).await
}

pub(crate) async fn carried_guest(document: &Document, host: &Host, guest: Option<&Guest>) -> Result<(), DeploymentError> {
    let Some(changing) = guest.filter(|wanted| !matches!(wanted, Guest::Made { running: true, edits: None })) else { return Ok(()) };
    let removal = agent(host, None).await?;
    crate::walk::guested(&Here { host, sizes: document.local.docker }, removal.iter().flatten().next(), changing).await
}

pub async fn apply(run: &mut Run, document: &Document, environment: &Target, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), DeploymentError> {
    let bound = parallel.map_or_else(processors, Ok)?;
    {
        match environment {
            Target::Local => Ok(()),
            Target::Named(name) if document.environment(name).is_some() => Err(DeploymentError::Unplaced { environment: name.clone() }),
            Target::Named(name) => Err(DeploymentError::Absent { environment: name.clone(), held: document.environments.iter().map(|held| held.id.name().clone()).collect() }),
        }?;
        run.bounded(async || {
            let (Local { guest: _, restarted: _, install, acquisitions, containers, daemons }, reached) = local(document, host, bound, Mode::Apply).await?;
            let containers = containers.ok_or_else(|| DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(&host.home)) })?;
            let rest = Local { guest: None, restarted: Vec::new(), install: Vec::new(), acquisitions, containers, daemons };
            printed(Printed::Plan, rest.to_string().as_bytes())?;
            let Local { guest: _, restarted: _, install: _, acquisitions: acquiring, containers: stepped, daemons: changing } = rest;
            carried(&Here { host, sizes: document.local.docker }, bound, install, reached.as_ref().map(|docker| (docker, acquiring, stepped)), &changing).await
        })
        .await
    }
}
