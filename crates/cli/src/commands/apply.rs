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

struct Here<'apply> {
    host: &'apply Host,
    sizes: zirbana_document::Docker,
    docker: Option<Docker>,
}

impl Drivers for Here<'_> {
    type Error = EngineError;
    type Fault = DriverError;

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

    async fn contained(&self, change: docker::Change) -> Result<(), NEVec<DriverError>> {
        match &self.docker {
            Some(docker) => Box::pin(changed(docker, change)).await,
            None => Ok(()),
        }
    }
}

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
        let Plan::Local { guest: _, restarted: _, install: installing, containers: Some(stepped), daemons: changing } = plan else { return Ok(()) };
        let here = Here { host, sizes: document.local.as_ref().map_or_default(|local| local.docker), docker };
        carried(&here, bound, installing, stepped, &changing).await
    })
}
