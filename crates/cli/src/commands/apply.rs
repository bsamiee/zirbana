use core::num::NonZero;
use std::collections::BTreeSet;
use std::env;

use nonempty_collections::NEVec;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};
use zirbana_document::{DockerStart, Document};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::{Docker, changed, guest};
use zirbana_drivers::supervisor::{self, On};
use zirbana_executor::{Drivers, carried};
use zirbana_planner::docker::guest::{Guest, agent, file};
use zirbana_planner::docker::{self, Steps, endpoint};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::plan::Local;
use zirbana_planner::supervisor::{Act, Change, located, own, path};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Name, Os, Scope};

use super::emit::emitted;
use super::plan::{changes, docker, install, named, needed, steps};
use super::tend::tended;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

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
        let unread = |source| EngineError::System { operation: Operation::Memory, source };
        let memory = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())).map_err(|source| unread(Some(source)))?.total_memory();
        let (processors, memory) = (processors()?, NonZero::new(memory).ok_or_else(|| unread(None))?);
        let script = guest::prepared(home).await?;
        Ok(guest::carried(guest, &file(&self.sizes, processors, memory, &script), home, &self.host.path).await?)
    }

    async fn copied(&self, version: &str) -> Result<(), EngineError> {
        let copy = kept(Scope::User, &self.host.home.home, Own::Engine { version });
        Ok(supervisor::placed(On::Here(SYSTEM), Scope::User, &(copy, env::current_exe()?)).await?)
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
    if matches!(SYSTEM, Os::Linux) {
        return Ok((None, Vec::new(), None));
    }
    let here = Here { host, sizes: document.local.docker, docker: None };
    let lock = guest::locked(&host.home.home).await?;
    let needed = needed(document, host, needs).await?;
    let restarted = match &needed {
        Some(Guest::Made { running: true, edits: Some(_) }) => guest::running(&docker(host).await?).await?,
        Some(Guest::Make | Guest::Made { running: _, edits: _ }) | None => Vec::new(),
    };
    if let Some(changing) = needed.as_ref().filter(|needed| !matches!(needed, Guest::Made { running: true, edits: None })) {
        let login = (here.sizes.start == Some(DockerStart::Login)).then(|| agent(&host.home.home)).transpose()?;
        let agent = login.map(|daemon| Change { name: own(daemon.id.name.as_ref()), scope: Scope::User, act: Act::Remove(BTreeSet::new()), upload: None, ready: None });
        zirbana_executor::guested(&here, agent.as_ref(), changing).await?;
    }
    Ok((needed, restarted, Some(lock)))
}

pub(crate) fn run(environment: &Name, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), EngineError> {
    let (written, document) = emitted(&host.home.home)?;
    if named(&document, environment)?.is_some() {
        return Err(EngineError::Unplaced { environment: environment.clone() });
    }
    let Resources { containers: resolved, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let bound = parallel.map_or_else(processors, Ok)?;
    runtime()?.block_on(async {
        let found = supervisor::found(On::Here(SYSTEM), path(SYSTEM), &stated).await?;
        let supervised = located(stated, &found).map_err(|refusals| written.refused(refusals))?;
        let install = install(host).await?;
        tended(&host.home.home, bound).await;
        let (guest, restarted, _lock) = guested(&document, host, !resolved.is_empty()).await?;
        let reach = match SYSTEM {
            Os::Macos => guest.is_some(),
            Os::Linux => !resolved.is_empty() || fs_err::tokio::try_exists(endpoint(SYSTEM, &host.home.home)).await?,
        };
        let docker = if reach { Some(docker(host).await?) } else { None };
        let containers = match &docker {
            Some(docker) => steps(docker, host, &document.backend, &resolved, &[], bound).await?,
            None => Steps::default(),
        };
        let daemons = changes(host, &document, environment, &supervised).await?;
        let local = Local { guest, restarted, install, containers, daemons };
        crate::printed("the plan", local.to_string().as_bytes())?;
        let Local { guest: _, restarted: _, install: installing, containers: stepped, daemons: changing } = local;
        let here = Here { host, sizes: document.local.docker, docker };
        carried(&here, bound, installing, stepped, &changing).await
    })
}
