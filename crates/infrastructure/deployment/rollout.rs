use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::containers::ports::published;
use zirbana_docker::{Daemon, Docker, Label, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::Machine;
use zirbana_placement::services::Instance;
use zirbana_state::environment::{DeploymentIdentity, StateBasis};
use zirbana_state::file::update;
use zirbana_state::journal::ReleaseSource;
use zirbana_state::record::{Record, Replaced, assign_ports};

use crate::DeploymentError;
use crate::application::process::Launch;
use crate::development::guest;
use crate::development::sessions::version;
use crate::host::{Host, Run, lock, processors};
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::{WorkloadLabel, labelled, project, session};
use crate::plan::{Mode, Target, local, local_resources};
use crate::report::{Local, Plan};
use crate::services::assembly::PartLifetime;
use crate::services::{Services, apply_with_ports};

// --- [RESULT] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    pub release: Option<DeploymentIdentity>,
    pub machines: BTreeMap<Name, MachineApplied>,
    #[serde(serialize_with = "failures")]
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
    pub expected: Option<StateBasis>,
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

fn failures<S: Serializer>(failed: &[(Name, DeploymentError)], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(failed.iter().map(|(target, error)| (target, Report::new(error).to_string())))
}

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) enum LocalApply<'plan> {
    Durable(&'plan mut Plan),
    Session,
}

pub(crate) async fn holding_project(host: &Host, project: &Project) -> Result<Lock, DeploymentError> {
    let file = EngineHome::User(&host.home).path(Location::ProjectLock { project: &project.to_string() });
    lock(file, Access::Exclusive).await
}

pub(crate) async fn applied_services(
    (docker, daemon): (&Docker, &Daemon),
    (document, host): (&Document, &Host),
    (containers, instances): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], &[Instance]),
    services: &Services<'_>,
    mut mode: LocalApply<'_>,
    bound: NonZero<usize>,
) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>), DeploymentError> {
    let home = EngineHome::User(&host.home);
    let store = home.path(Location::Directory(Directory::Store));
    let backend = &document.backend;
    let project = services.project;
    let names = services.names().cloned().collect::<Vec<_>>();
    let owner = session(home, &version(&host.engine)?, &project.name)?;
    let mut replaced = BTreeMap::new();
    let applied = apply_with_ports((docker, daemon, project), &names, bound, services.reserved_ports(), Record::default(), async |engine, host_daemon, refused, previous| {
        let mut observed = engine.observe_project(project, bound).await?;
        observed.home = Some(owner.home.clone());
        if let LocalApply::Durable(plan) = &mut mode {
            plan.observe_local(&observed);
        }
        let publishing = published(&observed.containers);
        let record = match names.as_slice() {
            [] => previous,
            _ => {
                let (saved, moved) = update(&store, backend, |before| {
                    let drawn = services.credentials(before.place(instances.iter().map(crate::services::state_placement))?, &observed)?;
                    Ok(assign_ports(drawn, services.ports(), &publishing, refused)?)
                })
                .await?;
                moved.into_iter().for_each(|Replaced { instance, port, was }| {
                    replaced.entry((instance, port)).or_insert(was);
                });
                saved
            }
        };
        let durable = observed
            .containers
            .iter()
            .filter_map(|container| {
                let labels = container.config.as_ref()?.labels.as_ref();
                (labelled(labels, WorkloadLabel::Member).is_some() && labelled(labels, Label::Session).is_none()).then_some(())?;
                Some(container.name.as_deref()?.trim_start_matches('/').to_owned())
            })
            .collect();
        let lifetime = match &mode {
            LocalApply::Durable(_) => PartLifetime::Durable,
            LocalApply::Session => {
                observed.retain_others = true;
                PartLifetime::Development { owner: &owner, durable: &durable }
            }
        };
        let operations = services.changes(&record, (host, engine, host_daemon), (containers, None, None), observed, lifetime, None).await?;
        if let LocalApply::Durable(plan) = &mut mode {
            plan.execute_local(&operations);
        }
        Ok((record, operations))
    })
    .await?;
    if !names.is_empty() {
        update(&store, backend, |_| Ok((applied.record.clone(), ()))).await?;
    }
    applied.effects?;
    if !names.is_empty() {
        crate::application::seeds::claimed(document, host, async |claim| {
            let revision = zirbana_state::unit::Revision::new(host.started);
            let claim = tokio::sync::Mutex::new(claim);
            let effects = services
                .reconcile(docker, &applied.record, async |instance, plan| crate::application::seeds::intend(document, instances, instance, plan, revision, None, *claim.lock().await).await)
                .await?;
            let acknowledged = crate::application::seeds::acknowledge((docker, project), document, instances, (&effects.created, effects.failures.is_none()), None, claim.into_inner()).await;
            let failures = effects.failures.into_iter().map(DeploymentError::Driver).chain(acknowledged.err()).collect::<Vec<_>>();
            NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::observations(errors)))
        })
        .await?;
    }
    Ok((applied.record, replaced))
}

pub async fn apply(run: &mut Run, document: &Document, environment: &Target, parallel: Option<NonZero<usize>>, host: &Host) -> Result<Applied, DeploymentError> {
    if let Target::Named(name) = environment {
        return crate::plan::Proposal::prepare(run, document, name, host, parallel).await?.apply(run, None).await;
    }
    let bound = parallel.map_or_else(processors, Ok)?;
    run.bounded(async || {
        let resources = local_resources(document)?;
        let project = project(&document.backend, &literal!(Name, LOCAL));
        let services = Services::resolve(&host.root, &project, &resources.instances, &document.local.postgres, bound).await?;
        let (mut report, reached) = Box::pin(local(document, host, &resources, bound, Mode::Apply)).await?;
        report.services = services.names().cloned().collect();
        let holding = match reached {
            Some(_) => Some(holding_project(host, &project).await?),
            None if resources.containers.is_empty() && resources.instances.is_empty() => None,
            None => return Err(guest::stopped(EngineHome::User(&host.home)).into()),
        };
        let mut plan = Plan::local(document, &resources, &report, None);
        let Local { install, daemons, .. } = report;
        install_local(host, install, &resources.daemons, &service_prefix(&document.backend, &literal!(Name, LOCAL))).await?;
        let services = async {
            match reached {
                Some((docker, daemon)) =>
                    applied_services((&docker, &daemon), (document, host), (&resources.containers, &resources.instances), &services, LocalApply::Durable(&mut plan), bound).await.map(drop),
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
