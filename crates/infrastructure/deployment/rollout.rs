use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::containers::ports::published;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::{Daemon, Docker, Label};
use zirbana_machine::Machine;
use zirbana_placement::services::Instance;
use zirbana_state::records::{Fingerprint, Revision};

use crate::DeploymentError;
use crate::application::process::Launch;
use crate::application::seeds;
use crate::development::guest;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, processors};
use crate::journal::ReleaseSource;
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::{CheckoutDocker, WorkloadLabel, checkout, labelled, session};
use crate::plan::{Mode, Target, local, local_workloads};
use crate::record::{Record, Replaced, assign_ports};
use crate::report::outcomes::ErrorReport;
use crate::report::{Local, Plan};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::apply_with_ports;
use crate::state::{Claim, DeploymentIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    pub release: Option<DeploymentIdentity>,
    pub machines: BTreeMap<Name, MachineApplied>,
    #[serde_as(serialize_as = "Vec<(_, ErrorReport)>")]
    pub failures: Vec<(Name, DeploymentError)>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineApplied {
    pub host: String,
    pub services: Vec<PublishedService>,
    pub processes: Vec<Launch>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

#[derive(Debug, Clone, Copy)]
pub struct Promotion {
    pub source: ReleaseSource,
    pub expected: Option<Fingerprint>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ApplyReport {
    Applied(Box<Applied>),
    PartialPlan(Box<Plan>),
}

impl ApplyReport {
    pub fn of(result: Result<Applied, DeploymentError>) -> Result<Self, DeploymentError> {
        match result {
            Ok(applied) => Ok(Self::Applied(Box::new(applied))),
            Err(DeploymentError::PartialPlan(plan)) => Ok(Self::PartialPlan(plan)),
            Err(error) => Err(error),
        }
    }

    #[must_use]
    pub fn into_failure(self) -> Option<DeploymentError> {
        match self {
            Self::Applied(applied) => NEVec::try_from_vec(applied.failures).map(DeploymentError::Machines),
            Self::PartialPlan(plan) => Some(DeploymentError::PartialPlan(plan)),
        }
    }
}

impl fmt::Display for ApplyReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied(applied) => write!(out, "{applied}"),
            Self::PartialPlan(plan) => write!(out, "{plan}"),
        }
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.plan)?;
        for (machine, outcome) in &self.machines {
            for PublishedService { instance, port, endpoint } in &outcome.services {
                writeln!(out, "{machine} {instance} port {port} at {endpoint} on {}", outcome.host)?;
            }
            for process in &outcome.processes {
                match process.endpoint() {
                    Some(_) => writeln!(out, "{machine} {process} on {}", outcome.host)?,
                    None => writeln!(out, "{machine} {process}")?,
                }
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn applied_services(
    (docker, daemon): (&Docker, &Daemon),
    (document, host): (&Document, &Host),
    (containers, instances): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], &[Instance]),
    services: &Services<'_>,
    mut plan: Option<&mut Plan>,
    bound: NonZero<usize>,
) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>), DeploymentError> {
    let project = services.project;
    let store = host.records(project);
    let names = services.names().cloned().collect::<Vec<_>>();
    let owner = session(EngineHome::User(&host.home), &host.engine.version, &project.name)?;
    let mut ownership = CheckoutDocker::read(&store).await?;
    ownership.require(&host.root, daemon.info.id.as_deref())?;
    let requested = !containers.is_empty() || !instances.is_empty() || plan.is_none() && !document.apps.is_empty();
    let mut replaced = BTreeMap::new();
    let (record, failed) = apply_with_ports((docker, daemon, project), &names, bound, services.reserved_ports(), Record::default(), async |engine, host_daemon, refused, previous| {
        let mut observed = engine.observe_project(project, bound).await?;
        let belongs = |labels| labelled(labels, Label::Project) == Some(project.name.as_str());
        let found = !observed.containers.is_empty() || observed.networks.iter().any(|network| belongs(network.labels.as_ref())) || observed.volumes.iter().any(|volume| belongs(Some(&volume.labels)));
        ownership.bind((&store, &host.root), (engine, host_daemon.info.id.as_deref()), (requested, found))?;
        observed.home = Some(owner.home.clone());
        plan.iter_mut().for_each(|plan| plan.observe_local(&observed));
        let publishing = published(&observed.containers);
        let record = match names.as_slice() {
            [] => previous,
            _ => {
                let recording = async |claim: &Claim| {
                    claim
                        .update(|state| {
                            let placed = core::mem::take(&mut state.contents.record).place(instances.iter().map(|instance| (instance, instance.placed)))?;
                            let (assigned, moved) = assign_ports(services.credentials(placed, &observed)?, services.ports(), &publishing, refused)?;
                            state.contents.record = assigned.clone();
                            Ok::<_, DeploymentError>((assigned, moved))
                        })
                        .await
                };
                let (saved, moved) = seeds::claimed((document, project), host, recording).await?;
                moved.into_iter().for_each(|Replaced { instance, port, was }| {
                    replaced.entry((instance, port)).or_insert(was);
                });
                saved
            }
        };
        let durable = observed.containers.iter().filter_map(|container| {
            let labels = labels(container);
            (labelled(labels, WorkloadLabel::ServiceEngine).is_some() && labelled(labels, Label::Session).is_none()).then(|| name_of(container).map(str::to_owned)).flatten()
        });
        let durable = durable.collect();
        let lifetime = match plan {
            Some(_) => ServiceLifetime::Durable,
            None => ServiceLifetime::Development { owner: &owner, durable: &durable },
        };
        observed.retain_others = plan.is_none();
        let operations = services.changes(&record, (host, engine, host_daemon), (containers, None, None), observed, lifetime, None).await?;
        plan.iter_mut().for_each(|plan| plan.execute_local(&operations));
        Ok((record, operations))
    })
    .await?;
    let recording = async |claim: &Claim| {
        claim
            .update(|state| {
                state.contents.record = record.clone();
                Ok::<_, DeploymentError>(())
            })
            .await
    };
    OptionFuture::from((!names.is_empty()).then(|| seeds::claimed((document, project), host, recording))).await.transpose()?;
    NEVec::try_from_vec(failed).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
    if !names.is_empty() {
        seeds::claimed((document, project), host, async |claim| {
            let revision = Revision::new(host.started);
            let recording = async |instance: &Name, created: &BTreeSet<String>| seeds::intend(document, instances, instance, created, revision, None, claim).await;
            let (created, failures) = services.reconcile(docker, &record, &BTreeSet::new(), recording).await?;
            let acknowledged = seeds::acknowledge((docker, project), document, instances, (&created, failures.is_none()), None, claim).await;
            DeploymentError::all(failures.into_iter().map(DeploymentError::Driver).chain(acknowledged.err()))
        })
        .await?;
    }
    Ok((record, replaced))
}

pub async fn apply(run: &mut Run, document: &Document, environment: &Target, parallel: Option<NonZero<usize>>, host: &Host) -> Result<Applied, DeploymentError> {
    if let Target::Named(name) = environment {
        return Box::pin(crate::plan::Proposal::prepare(run, document, name, host, parallel).await?.apply(run, None)).await;
    }
    let bound = parallel.map_or_else(processors, Ok)?;
    run.bounded(async || {
        let resources = local_workloads(document, host, bound).await?;
        let project = checkout(&document.backend, &host.root);
        let services = Services::resolve(&host.root, &project, &resources.instances, &document.local.postgres, bound).await?;
        let holding = host.register(&project).await?;
        let (mut report, reached) = Box::pin(local(document, host, &resources, bound, Mode::Apply)).await?;
        report.services = services.names().cloned().collect();
        if reached.is_none() && !(resources.containers.is_empty() && resources.instances.is_empty()) {
            return Err(guest::stopped(EngineHome::User(&host.home)).into());
        }
        let mut plan = Plan::local(document, &resources, &report, None);
        let Local { install, daemons, .. } = report;
        install_local(host, install, &resources.daemons, &service_prefix(&project)).await?;
        let services = async {
            match reached {
                Some((docker, daemon)) => applied_services((&docker, &daemon), (document, host), (&resources.containers, &resources.instances), &services, Some(&mut plan), bound).await.map(drop),
                None => Ok(()),
            }
        };
        let applied = tokio::join!(services, async { manager(Machine::Local, &host.home).apply(&daemons, bound).await.map_err(DeploymentError::from) });
        let failures = <[_; 2]>::from(applied).into_iter().filter_map(Result::err).map(|error| (literal!(Name, LOCAL), error)).collect();
        drop(holding);
        Ok(Applied { plan, release: None, machines: BTreeMap::new(), failures })
    })
    .await
}
