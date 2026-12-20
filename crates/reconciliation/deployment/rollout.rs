use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};
use zirbana_docker::container::published;
use crate::services::assembly::PartLifetime;
use zirbana_docker::endpoint::{Daemon, Docker};
use zirbana_docker::guest::{Guest, file, prepared};
use zirbana_docker::project::{Label, Project, SessionHome, labelled, project};
use zirbana_docker::rollout::observe_project;
use zirbana_document::literal;
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::identity::LOCAL;
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_document::host::paths::{EngineHome, Location, Directory};
use zirbana_plan::services::Instance;
use zirbana_state::environment::{DeploymentIdentity, StateBasis};
use zirbana_state::file::update;
use zirbana_state::journal::ReleaseSource;
use zirbana_state::record::{Record, Replaced, assign_ports};
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::jobs::Act;
use zirbana_supervisor::housekeeping::Install;

use crate::application::process::Launch;
use crate::host::{Host, Run, locked, processors};
use crate::plan::{Mode, Target, agent, local, local_resources};
use crate::report::{Local, Plan};
use crate::services::{Services, apply_with_ports};
use crate::DeploymentError;

// --- [RESULT] ---------------------------------------------------------------------------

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

impl Applied {
    pub fn into_result(self) -> Result<(), DeploymentError> { NEVec::try_from_vec(self.failures).map_or(Ok(()), |failed| Err(DeploymentError::Machines(failed))) }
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

pub(crate) async fn install_engine(host: &Host, installations: Vec<Install>) -> Result<(), DeploymentError> {
    for Install { version, differs, timer } in installations {
        if differs {
            let copy = EngineHome::new(timer.job.scope, &host.home).path(Location::Engine { version: &version });
            zirbana_supervisor::endpoint::install_executable(Endpoint::Here(SYSTEM), timer.job.scope, &host.engine, &copy).await?;
        }
        if !matches!(timer.act, Act::Unchanged) {
            timer.apply(Endpoint::Here(SYSTEM), &host.home).await?;
        }
    }
    Ok(())
}

pub(crate) async fn start_guest(document: &Document, host: &Host, guest: Option<&Guest>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let Some(changing) = guest.filter(|wanted| !matches!(wanted, Guest::Made { running: true, edits: None })) else { return Ok(()) };
    agent(host, None).await?.apply(Endpoint::Here(SYSTEM), &host.home, bound).await?;
    let script = prepared(&host.home).await?;
    Ok(zirbana_docker::guest::carried(changing, &file(&document.local.docker, &script)?, &host.home, &host.path).await?)
}

pub(crate) async fn holding_project(host: &Host, project: &Project) -> Result<fs_err::File, DeploymentError> {
    let file = EngineHome::User(&host.home).path(Location::ProjectLock { project: &project.to_string() });
    locked(file, fs_err::File::lock).await
}

pub(crate) async fn applied_services(
    (docker, daemon): (&Docker, &Daemon),
    (document, host): (&Document, &Host),
    (containers, instances): (&[Container<Keep<Start, Restart, NonZero<u16>>>], &[Instance]),
    services: &Services<'_>,
    mut mode: LocalApply<'_>,
    bound: NonZero<usize>,
) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>), DeploymentError> {
    let home = EngineHome::User(&host.home);
    let store = home.path(Location::Directory(Directory::Store));
    let backend = &document.backend;
    let project = services.project;
    let names = services.names().cloned().collect::<Vec<_>>();
    let session = SessionHome::new(home)?;
    let mut replaced = BTreeMap::new();
    let applied = apply_with_ports(docker, daemon, &names, bound, services.reserved_ports(), Record::default(), async |engine, host_daemon, refused, previous| {
        let mut observed = observe_project(engine, project, bound).await?;
        observed.local_session = Some(session.clone());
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
                (labelled(labels, Label::Member).is_some() && labelled(labels, Label::Session).is_none()).then_some(())?;
                Some(container.name.as_deref()?.trim_start_matches('/').to_owned())
            })
            .collect();
        let lifetime = match &mode {
            LocalApply::Durable(_) => PartLifetime::Durable,
            LocalApply::Session => {
                observed.retaining = true;
                PartLifetime::Development { home, durable: &durable }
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
            let effects = services.reconcile(docker, &applied.record, async |instance, plan| {
                crate::application::seeds::intend(document, instances, instance, plan, revision, None, *claim.lock().await).await
            }).await?;
            let acknowledged = crate::application::seeds::acknowledge((docker, project), document, instances, (&effects.created, effects.failures.is_none()), None, claim.into_inner()).await;
            let failures = effects.failures.into_iter().map(DeploymentError::Driver).chain(acknowledged.err()).collect::<Vec<_>>();
            NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::observations(errors)))
        }).await?;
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
            None => return Err(zirbana_docker::endpoint::stopped(SYSTEM, EngineHome::User(&host.home)).into()),
        };
        let mut plan = Plan::local(document, &resources, &report, None);
        let Local { install, daemons, .. } = report;
        install_engine(host, install).await?;
        let services = async {
            match reached {
                Some((docker, daemon)) =>
                    applied_services((&docker, &daemon), (document, host), (&resources.containers, &resources.instances), &services, LocalApply::Durable(&mut plan), bound).await.map(drop),
                None => Ok(()),
            }
        };
        let applied = tokio::join!(services, async { daemons.apply(Endpoint::Here(SYSTEM), &host.home, bound).await.map_err(DeploymentError::from) });
        let failures = <[_; 2]>::from(applied).into_iter().filter_map(Result::err).map(|error| (literal!(Name, LOCAL), error)).collect();
        drop(holding);
        Ok(Applied { plan, release: None, machines: BTreeMap::new(), failures })
    })
    .await
}
