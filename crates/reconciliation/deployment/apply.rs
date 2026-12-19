use core::num::NonZero;
use std::collections::BTreeMap;
use std::env;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana_docker::{Daemon, Docker, Guest, Label, PartLifetime, Project, SessionHome, changed, file, labelled, observe_project, prepared, project, published};
use zirbana_document::{Container, Document, Keep, LOCAL, Name, Restart, SYSTEM, Scope, Start, literal};
use zirbana_image::{Image, acquire};
use zirbana_plan::{EngineHome, Instance, Own, Subfolder, kept};
use zirbana_state::{Record, Replaced, assign_ports, update};
use zirbana_supervisor::{Change, Endpoint};

use crate::host::{Host, Run, locked, printed, processors};
use crate::plan::{Mode, Target, agent, local, local_resources};
use crate::report::Local;
use crate::services::{Services, apply_with_ports};
use crate::walk::{Drivers, carried};
use crate::{DeploymentError, DriverError, Printed};

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Here<'apply> {
    pub(crate) host: &'apply Host,
    pub(crate) sizes: zirbana_document::Docker,
}

#[derive(Clone, Copy)]
pub(crate) enum LocalApply<'plan> {
    Durable(&'plan Local),
    Session,
}

impl Drivers for Here<'_> {
    type Docker = Docker;
    type Error = DeploymentError;
    type Fault = DriverError;

    async fn guest(&self, guest: &Guest) -> Result<(), DeploymentError> {
        let home = &self.host.home;
        let script = prepared(home).await?;
        Ok(zirbana_docker::carried(guest, &file(&self.sizes, &script), home, &self.host.path).await?)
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

pub(crate) async fn carried_guest(document: &Document, host: &Host, guest: Option<&Guest>) -> Result<(), DeploymentError> {
    match guest.filter(|wanted| !matches!(wanted, Guest::Made { running: true, edits: None })) {
        None => Ok(()),
        Some(changing) => {
            let removal = agent(host, None).await?;
            crate::walk::guested(&Here { host, sizes: document.local.docker }, removal.iter().flatten().next(), changing).await
        }
    }
}

pub(crate) async fn holding_project(host: &Host, project: &Project) -> Result<fs_err::File, DeploymentError> {
    let file = kept(EngineHome::User(&host.home), Own::ProjectLock { project: &project.to_string() });
    locked(file, fs_err::File::lock).await
}

pub(crate) async fn applied_services(
    (docker, daemon): (&Docker, &Daemon),
    (document, host): (&Document, &Host),
    (containers, instances): (&[Container<Keep<Start, Restart, NonZero<u16>>>], &[Instance]),
    services: &Services<'_>,
    mode: LocalApply<'_>,
    bound: NonZero<usize>,
) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>), DeploymentError> {
    let home = EngineHome::User(&host.home);
    let store = kept(home, Own::In(Subfolder::Store));
    let backend = &document.backend;
    let project = services.project;
    let names = services.names().cloned().collect::<Vec<_>>();
    let session = SessionHome::new(home)?;
    let mut replaced = BTreeMap::new();
    let record = apply_with_ports(docker, daemon, &names, bound, Record::default(), async |engine, host_daemon, refused, previous| {
        let mut observed = observe_project(engine, project, bound).await?;
        observed.local_session = Some(session.clone());
        let publishing = published(&observed.containers);
        let record = match names.as_slice() {
            [] => previous,
            _ => {
                let (saved, moved) = update(&store, backend, |before| {
                    let drawn = services.credentials(before.place(instances)?, &observed)?;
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
        let lifetime = match mode {
            LocalApply::Durable(_) => PartLifetime::Durable,
            LocalApply::Session => {
                observed.retaining = true;
                PartLifetime::Development { home, durable: &durable }
            }
        };
        let operations = services.changes(&record, host, (engine, host_daemon), containers, observed, lifetime).await?;
        if let LocalApply::Durable(report) = mode {
            printed(Printed::Plan, report.applying(&operations).to_string().as_bytes())?;
        }
        Ok((record, operations))
    })
    .await?;
    if !names.is_empty() {
        update(&store, backend, |_| Ok((record.clone(), ()))).await?;
        services.reconcile(docker, &record).await?;
    }
    Ok((record, replaced))
}

pub async fn apply(run: &mut Run, document: &Document, environment: &Target, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), DeploymentError> {
    let bound = parallel.map_or_else(processors, Ok)?;
    if let Some(named) = environment.environment(document)? {
        return crate::remote::apply(run, document, named, host, bound).await;
    }
    run.bounded(async || {
        let resources = local_resources(document)?;
        let project = project(&document.backend, &literal!(Name, LOCAL));
        let services = Services::resolve(&project, &resources.instances, &document.local.postgres, bound).await?;
        let (Local { install, daemons, .. }, reached) = Box::pin(local(document, host, &resources, bound, Mode::Apply)).await?;
        let here = Here { host, sizes: document.local.docker };
        let holding = match reached {
            Some(_) => Some(holding_project(host, &project).await?),
            None if resources.containers.is_empty() && resources.instances.is_empty() => None,
            None => return Err(zirbana_docker::stopped(SYSTEM, EngineHome::User(&host.home)).into()),
        };
        let report = Local { services: services.names().cloned().collect(), daemons, ..Local::default() };
        carried(&here, bound, install, None, &[]).await?;
        if let Some((docker, daemon)) = reached {
            applied_services((&docker, &daemon), (document, host), (&resources.containers, &resources.instances), &services, LocalApply::Durable(&report), bound).await?;
        } else {
            let report = Local { containers: Some(zirbana_docker::Steps::default()), ..report };
            printed(Printed::Plan, report.to_string().as_bytes())?;
            return carried(&here, bound, Vec::new(), None, &report.daemons).await;
        }
        let applied = carried(&here, bound, Vec::new(), None, &report.daemons).await;
        drop(holding);
        applied
    })
    .await
}
