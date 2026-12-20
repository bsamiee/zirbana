use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use itertools::Itertools;
use tokio::net::UnixStream;
use tokio::task::JoinSet;
use zirbana_docker::project::project;
use zirbana_document::literal;
use zirbana_document::definition::Document;
use zirbana_document::host::{Os, SYSTEM};
use zirbana_document::identity::LOCAL;
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_document::session::Label;
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_plan::instances::Instance;
use zirbana_session::client::Lease;
use zirbana_shares::error::SharesError;
use zirbana_state::record::Record;
use zirbana_supervisor::jobs::Change;

use crate::application::process::ProcessOutcome;
use crate::rollout::{LocalApply, apply_jobs, applied_services, start_guest, holding_project, install_engine};
use crate::host::{Host, locked};
use crate::housekeeping::tended;
use crate::plan::{agent, docker, local_daemons, local_resources, needed};
use crate::services::Services;
use crate::session::held;
use crate::worker::routes;
use crate::error::{DeploymentError, Exchange};

// --- [TYPES] ---------------------------------------------------------------------------

pub struct LocalSession {
    work: JoinSet<Result<(), SharesError>>,
    session: Option<Lease<UnixStream>>,
    apps: Vec<ProcessOutcome>,
    ports: BTreeMap<Name, BTreeMap<NonZero<u16>, PortAssignment>>,
    pub(crate) record: Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortAssignment {
    pub published: NonZero<u16>,
    pub previous: Option<NonZero<u16>>,
}

impl fmt::Debug for LocalSession {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("LocalSession").field("ports", &self.ports).field("processes", &self.apps.len()).finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl LocalSession {
    pub async fn start(document: &Document, host: &Host, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let resources = local_resources(document)?;
        let (install, daemons) = local_daemons(document, host, &resources, bound).await?;
        install_engine(host, install).await?;
        Box::pin(started(document, host, &resources.containers, &resources.instances, Some(&daemons), bound)).await
    }

    pub async fn wait(&mut self) -> Result<(), DeploymentError> {
        let closed = async {
            match &mut self.session {
                Some(session) => DeploymentError::Session { exchange: Exchange::Hold, source: session.closed().await },
                None => pending().await,
            }
        };
        tokio::pin!(closed);
        loop {
            let finished = tokio::select! {
                failure = &mut closed => return Err(failure),
                Some(result) = self.work.join_next() => result,
            };
            let failure: DeploymentError = match finished {
                Err(error) => std::io::Error::from(error).into(),
                Ok(Err(error)) => error.into(),
                Ok(Ok(())) => continue,
            };
            if self.work.is_empty() {
                return Err(failure);
            }
            tracing::error!(%failure, "PostgreSQL maintenance stopped for one database");
        }
    }

    pub const fn ports(&self) -> &BTreeMap<Name, BTreeMap<NonZero<u16>, PortAssignment>> { &self.ports }

    pub fn services(&self) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            for (instance, ports) in &self.ports {
                let entries = ports.iter().format_with(", ", |(port, assignment), entry| entry(&format_args!("{}:{} for port {port}", Ipv4Addr::LOCALHOST, assignment.published)));
                writeln!(out, "part {instance}: {entries}")?;
            }
            self.ports
                .iter()
                .flat_map(|(instance, ports)| ports.iter().filter_map(move |(port, assignment)| Some((instance, port, assignment.previous?, assignment.published))))
                .try_for_each(|(instance, port, before, published)| writeln!(out, "port {port} of part {instance} moved from {before}, which another process holds, to {published}"))
        })
    }

    pub fn processes(&self) -> &[ProcessOutcome] { &self.apps }
}

pub(crate) async fn started(
    document: &Document,
    host: &Host,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    instances: &[Instance],
    daemons: Option<&[Vec<Change>]>,
    bound: NonZero<usize>,
) -> Result<LocalSession, DeploymentError> {
    let project = project(&document.backend, &literal!(Name, LOCAL));
    let work = routes(instances, &document.backend)?;
    let services = Services::resolve(&host.root, &project, instances, &document.local.postgres, bound).await?;
    let apps = daemons.filter(|_| !document.apps.is_empty()).map(|_| document);
    let needs = apps.is_some() || !containers.is_empty() || !instances.is_empty();
    let home = EngineHome::User(&host.home);
    tended(&host.home, bound).await;
    let guarding =
        OptionFuture::from((SYSTEM == Os::Macos && zirbana_docker::endpoint::configured(SYSTEM, home)?.is_none()).then(|| locked(kept(home, Own::GuestLock), fs_err::File::lock))).await.transpose()?;
    start_guest(document, host, needed(document, host, needs).await?.as_ref()).await?;
    drop(guarding);
    let starting = agent(host, document.local.docker.start).await?;
    apply_jobs(host, &starting).await?;
    let runtime = OptionFuture::from(needs.then(async || {
        let (docker, daemon) = docker(host).await?.ok_or_else(|| zirbana_docker::endpoint::stopped(SYSTEM, home))?;
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let label = Label::try_new(project.to_string()).expect("a project's text");
        let session = held(&host.home, &host.engine, &label).await?;
        let holding = holding_project(host, &project).await?;
        let (record, replaced) = applied_services((&docker, &daemon), (document, host), (containers, instances), &services, LocalApply::Session, bound).await?;
        Ok::<_, DeploymentError>(((docker, daemon, holding), session, record, replaced))
    }))
    .await
    .transpose()?;
    apply_jobs(host, daemons.unwrap_or_default()).await?;
    let (runtime, session, record, replaced) = match runtime {
        Some((target, session, record, replaced)) => (Some(target), Some(session), record, replaced),
        None => (None, None, Record::default(), BTreeMap::new()),
    };
    let work = work.start(&record)?;
    let apps = OptionFuture::from(
        runtime.as_ref().zip(apps).map(|((docker, daemon, _holding), document)| Box::pin(crate::application::launched((docker, daemon, &project), document, host, instances, &record, bound))),
    )
    .await
    .transpose()?
    .unwrap_or_default();
    drop(runtime);
    let ports = services
        .names()
        .map(|instance| {
            let stored = record.instances.get(instance).ok_or_else(|| zirbana_plan::error::PlanError::Unrecorded { instance: instance.clone() })?;
            let ports = stored.ports.iter().map(|(&port, &published)| (port, PortAssignment { published, previous: replaced.get(&(instance.clone(), port)).copied() })).collect::<BTreeMap<_, _>>();
            Ok((instance.clone(), ports))
        })
        .filter_ok(|(_, ports)| !ports.is_empty())
        .collect::<Result<_, zirbana_plan::error::PlanError>>()?;
    Ok(LocalSession { session, work, apps, ports, record })
}
