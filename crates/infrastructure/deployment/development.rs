use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::Itertools;
use tokio::net::UnixStream;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;

use crate::application::image::{BuildInput, capture};
use crate::application::process::Launch;
use crate::development::sessions::held;
use crate::host::Host;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::checkout;
use crate::plan::{Mode, local_daemons, local_workloads};
use crate::record::Record;
use crate::rollout::applied_services;
use crate::services::Services;
use crate::worker::{Maintenance, routes};
use crate::{DeploymentError, Exchange};

// --- [MODULES] -------------------------------------------------------------------------

pub mod cleanup;
pub mod fixtures;
pub mod guest;
pub mod queries;
pub mod sessions;

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Session {
    work: Maintenance,
    lease: Option<Client<UnixStream>>,
    files: Vec<PathBuf>,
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
        let resources = local_workloads(document, host, bound).await?;
        let input = if document.apps.iter().any(|app| !matches!(app.source, Source::Image(_))) { Some(capture(host, &document.apps, bound).await?) } else { None };
        Box::pin(started(document, host, &resources.containers, &resources.instances, Some((&resources, input.as_ref())), bound)).await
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

    pub fn files(&self) -> &[PathBuf] { &self.files }
}

pub(crate) async fn started(
    document: &Document,
    host: &Host,
    containers: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
    instances: &[Instance],
    served: Option<(&Resources, Option<&BuildInput>)>,
    bound: NonZero<usize>,
) -> Result<Session, DeploymentError> {
    let project = checkout(&document.backend, &host.root);
    let mut work = routes(instances, &document.backend)?;
    let services = Services::resolve(&host.root, &project, instances, &document.local.postgres, bound).await?;
    let _holding = host.register(&project).await?;
    let (files, daemons) = match served {
        Some((resources, input)) => {
            let (install, daemons) = Box::pin(local_daemons(document, host, resources, bound, Mode::Apply)).await?;
            let files = match input {
                Some(input) => input.write(host, &document.apps).await?,
                None => Vec::new(),
            };
            Box::pin(install_local(host, install, &resources.daemons, &service_prefix(&project))).await?;
            (files, Some(daemons))
        }
        None => (Vec::new(), None),
    };
    let applications = served.filter(|_| !document.apps.is_empty()).map(|(resources, input)| ((document, input), resources));
    let needs = applications.is_some() || !containers.is_empty() || !instances.is_empty();
    let home = EngineHome::User(&host.home);
    let (change, guarding) = guest::prepare_guest(document, host, needs, bound).await?;
    guest::start_guest(document, host, change.as_ref(), bound).await?;
    drop(guarding);
    let supervisor = manager(Machine::Local, &host.home);
    supervisor.apply(&guest::agent(host, document.local.docker.start).await?, bound).await?;
    let runtime = OptionFuture::from(needs.then(async || {
        let (docker, daemon) = guest::docker(home).await?.ok_or_else(|| guest::stopped(home))?;
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let label = LeaseKey::try_new(&project.name).expect("a project's text");
        let session = held(&host.home, &host.engine, &label).await?;
        let (record, replaced) = Box::pin(applied_services((&docker, &daemon), (document, host), (containers, instances), &services, None, bound)).await?;
        Ok::<_, DeploymentError>(((docker, daemon), session, record, replaced))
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
            let stored = record.instances.get(instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(instance))?;
            let ports = stored.ports.iter().map(|(&port, &published)| (port, PortAssignment { published, previous: replaced.get(&(instance.clone(), port)).copied() })).collect::<BTreeMap<_, _>>();
            Ok((instance.clone(), ports))
        })
        .filter_ok(|(_, ports)| !ports.is_empty())
        .collect::<Result<_, zirbana_placement::PlanError>>()?;
    OptionFuture::from(daemons.as_ref().map(|daemons| supervisor.apply(daemons, bound))).await.transpose()?;
    if let Some((docker, ..)) = &runtime {
        work.retain(docker, &record, bound, |_| true).await?;
    }
    let work = work.start(&record)?;
    let launched = OptionFuture::from(
        runtime
            .as_ref()
            .zip(applications)
            .map(|((docker, daemon), (definition, resources))| Box::pin(crate::application::launched((docker, daemon, &project), definition, host, resources, &record, bound))),
    )
    .await
    .transpose();
    let apps = match launched {
        Ok(apps) => apps.unwrap_or_default(),
        Err(error) => return work.finish(Err(error)).await,
    };
    drop(runtime);
    Ok(Session { work, lease: session, files, apps, ports, record })
}
