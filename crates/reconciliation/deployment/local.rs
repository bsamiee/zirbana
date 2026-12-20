use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use itertools::Itertools;
use tokio::net::UnixStream;
use zirbana_docker::project::project;
use zirbana_document::literal;
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::identity::LOCAL;
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_document::host::paths::EngineHome;
use zirbana_plan::services::Instance;
use zirbana_session::{Client, Label};
use zirbana_state::record::Record;
use zirbana_supervisor::endpoint::Endpoint;

use crate::application::process::Launch;
use crate::rollout::{LocalApply, applied_services, start_guest, holding_project, install_engine};
use crate::host::Host;
use crate::plan::{Mode, agent, docker, local_daemons, local_resources, prepare_guest};
use crate::services::Services;
use crate::session::held;
use crate::worker::{Maintenance, routes};
use crate::{DeploymentError, Exchange};

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Session {
    work: Maintenance,
    lease: Option<Client<UnixStream>>,
    apps: Vec<Launch>,
    ports: BTreeMap<Name, BTreeMap<NonZero<u16>, PortAssignment>>,
    pub(crate) record: Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortAssignment {
    pub published: NonZero<u16>,
    pub previous: Option<NonZero<u16>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Session").field("ports", &self.ports).field("processes", &self.apps.len()).finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Session {
    pub async fn start(document: &Document, host: &Host, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let resources = local_resources(document)?;
        let (install, daemons) = local_daemons(document, host, &resources, bound, Mode::Apply).await?;
        install_engine(host, install).await?;
        Box::pin(started(document, host, &resources.containers, &resources.instances, Some(&daemons), bound)).await
    }

    pub async fn wait(&mut self) -> Result<(), DeploymentError> {
        let closed = async {
            match &mut self.lease {
                Some(session) => DeploymentError::Session { exchange: Exchange::Hold, source: session.closed().await },
                None => pending().await,
            }
        };
        tokio::select! {
            failure = closed => Err(failure),
            result = self.work.wait() => result,
        }
    }

    pub async fn hold(mut self, run: &mut crate::host::Run) -> Result<(), DeploymentError> {
        let result = run.held(async || self.wait().await).await;
        self.finish(result).await
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> { self.work.finish(result).await }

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

    pub fn processes(&self) -> &[Launch] { &self.apps }
}

pub(crate) async fn started(
    document: &Document,
    host: &Host,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    instances: &[Instance],
    daemons: Option<&zirbana_supervisor::jobs::Plan>,
    bound: NonZero<usize>,
) -> Result<Session, DeploymentError> {
    let project = project(&document.backend, &literal!(Name, LOCAL));
    let work = routes(instances, &document.backend)?;
    let services = Services::resolve(&host.root, &project, instances, &document.local.postgres, bound).await?;
    let applications = daemons.filter(|_| !document.apps.is_empty()).map(|_| document);
    let needs = applications.is_some() || !containers.is_empty() || !instances.is_empty();
    let home = EngineHome::User(&host.home);
    let (guest, guarding) = prepare_guest(document, host, needs, bound).await?;
    start_guest(document, host, guest.as_ref(), bound).await?;
    drop(guarding);
    let starting = agent(host, document.local.docker.start).await?;
    starting.apply(Endpoint::Here(SYSTEM), &host.home, bound).await?;
    let runtime = OptionFuture::from(needs.then(async || {
        let (docker, daemon) = docker(host).await?.ok_or_else(|| zirbana_docker::endpoint::stopped(SYSTEM, home))?;
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let label = Label::try_new(project.to_string()).expect("a project's text");
        let session = held(&host.home, &host.engine, &label).await?;
        let holding = holding_project(host, &project).await?;
        let (record, replaced) = Box::pin(applied_services((&docker, &daemon), (document, host), (containers, instances), &services, LocalApply::Session, bound)).await?;
        Ok::<_, DeploymentError>(((docker, daemon, holding), session, record, replaced))
    }))
    .await
    .transpose()?;
    let (runtime, session, record, replaced) = match runtime {
        Some((target, session, record, replaced)) => (Some(target), Some(session), record, replaced),
        None => (None, None, Record::default(), BTreeMap::new()),
    };
    let ports = services
        .names()
        .map(|instance| {
            let stored = record.instances.get(instance).ok_or_else(|| zirbana_plan::PlanError::Unrecorded { instance: instance.clone() })?;
            let ports = stored.ports.iter().map(|(&port, &published)| (port, PortAssignment { published, previous: replaced.get(&(instance.clone(), port)).copied() })).collect::<BTreeMap<_, _>>();
            Ok((instance.clone(), ports))
        })
        .filter_ok(|(_, ports)| !ports.is_empty())
        .collect::<Result<_, zirbana_plan::PlanError>>()?;
    OptionFuture::from(daemons.map(|planned| planned.apply(Endpoint::Here(SYSTEM), &host.home, bound))).await.transpose()?;
    let work = work.start(&record)?;
    let launched = OptionFuture::from(
        runtime.as_ref().zip(applications).map(|((docker, daemon, _holding), definition)| Box::pin(crate::application::launched((docker, daemon, &project), definition, host, instances, &record, bound))),
    )
    .await
    .transpose();
    let apps = match launched {
        Ok(apps) => apps.unwrap_or_default(),
        Err(error) => return work.finish(Err(error)).await,
    };
    drop(runtime);
    Ok(Session { work, lease: session, apps, ports, record })
}
