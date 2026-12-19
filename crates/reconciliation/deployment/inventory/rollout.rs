use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::Serialize;
use zirbana_docker::{Docker, Label, Project, ProjectObservation, dialed, labelled, name, observe_project, read};
use zirbana_document::postgres::{Installation, LIMITS, POOLER, POOLER_PORT, PORT, Setting};
use zirbana_document::{Member, Name, form};
use zirbana_image::Image;
use zirbana_plan::{Hosting, Instance, Placed, Placement};
use zirbana_shares::postgres::{ExtensionChange, ExtensionRequest, extension_changes, pooler};
use zirbana_ssh::Connection;
use zirbana_state::EnvironmentState;

use super::{Inventory, ssh};
use crate::DeploymentError;
use crate::services::postgres::{Changes, argument};
use crate::shares::{container, postgres_admin, postgres_port};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Service {
    image: String,
    pull: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    running_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parameters: Option<Changes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<BTreeMap<String, Vec<ExtensionChange>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pooler_loaded: Option<bool>,
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", if self.pull { "pull" } else { "cached" }, self.image)?;
        if let Some(volume) = &self.volume {
            write!(f, ", reuse volume {volume}")?;
        }
        if let Some(parameters) = &self.parameters {
            if !parameters.restart.is_empty() {
                write!(f, ", restart for {}", parameters.restart.iter().format(", "))?;
            } else if !parameters.reload.is_empty() {
                write!(f, ", reload {}", parameters.reload.iter().format(", "))?;
            } else if !parameters.loaded {
                f.write_str(", reload pending configuration")?;
            }
        }
        if self.pooler_loaded == Some(false) {
            f.write_str(", reload pending PgBouncer limits")?;
        }
        self.extensions.iter().flatten().try_for_each(|(database, changes)| {
            changes.iter().try_for_each(|change| {
                let previous = change.installed.as_deref().unwrap_or("absent");
                let dependency = if change.dependency { " (dependency)" } else { "" };
                write!(f, "\n    {database} {} {previous} → {}{dependency}", change.name, change.version)
            })
        })
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Machine<'host> {
    project: &'host Project,
    connection: &'host Connection,
    state: &'host EnvironmentState,
    settings: &'host BTreeMap<String, Setting>,
    docker: Docker,
    observed: ProjectObservation,
    bound: NonZero<usize>,
}

impl Machine<'_> {
    fn running(&self, unit: &str) -> Option<&bollard::models::ContainerInspectResponse> {
        self.observed.containers.iter().find(|held| {
            held.name.as_ref().is_some_and(|name| name.trim_start_matches('/') == unit) && held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true))
        })
    }

    async fn service(&self, instance: &Instance<Placed>, member: Member) -> Result<Service, DeploymentError> {
        let target = instance.name();
        let unit = name(self.project, target);
        let stored = self.state.record.instances.get(target);
        let volume = self.observed.volumes.iter().find(|volume| volume.name == unit);
        if let Some(record) = stored
            && let Some(reason) = crate::services::lost_volume(record, &unit, volume)
        {
            return Err(DeploymentError::Unsupported { target: target.clone(), reason });
        }
        let volume = volume.map(|held| held.name.clone());
        let running = self.running(&unit);
        let config = running.and_then(|container| container.config.as_ref());
        let running_image = labelled(config.and_then(|body| body.labels.as_ref()), Label::Image).map(str::to_owned);
        let databases = instance
            .shares
            .iter()
            .filter_map(|share| match &share.kind {
                zirbana_plan::ShareKind::Database { extensions, settings, .. } => Some((share.spelling.as_str(), ExtensionRequest { extensions, settings })),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        let unsupported = |reason| DeploymentError::Unsupported { target: target.clone(), reason };
        let (image, desired) = match member {
            Member::Postgres => {
                let requested = Installation::requested(databases.iter().map(|(&database, request)| (database, request.extensions))).map_err(unsupported)?;
                let installation = match &volume {
                    Some(_) => requested.preserving(stored.and_then(|record| record.postgres.as_deref())).map_err(unsupported)?,
                    None => requested,
                };
                (Image::resolve(installation.image()), Some(installation.parameters(self.settings).map_err(unsupported)?))
            }
            _ => (Image::resolve(member), None),
        };
        let pull = !image.present(&self.docker).await?;
        let identity = running.and_then(|held| held.id.as_deref()).filter(|_| config.and_then(|body| body.cmd.as_ref()).is_some_and(|args| args.contains(&argument())));
        let parameters =
            OptionFuture::from(identity.zip(desired.as_ref()).map(|(id, settings)| Changes::read(&self.docker, id, settings, stored.and_then(|record| record.system_identifier)))).await.transpose()?;
        let compatible = member == Member::Postgres && running_image.as_deref() == Some(image.digest.to_string().as_str());
        let known = stored.filter(|_| compatible);
        let (proposed, pool) = tokio::join!(OptionFuture::from(known.map(|record| self.extensions(target, record, &databases))), OptionFuture::from(known.map(|record| self.pooler(target, record))),);
        let extensions = proposed.transpose()?;
        let pooler_loaded = pool.transpose()?.flatten();
        Ok(Service { image: image.name, pull, running_image, volume, parameters, extensions, pooler_loaded })
    }

    async fn pooler(&self, instance: &Name, stored: &zirbana_state::Instance) -> Result<Option<bool>, DeploymentError> {
        let name = container(self.project, instance, Some(POOLER))?;
        let Some(id) = self.running(&name).and_then(|held| held.id.as_deref()) else { return Ok(None) };
        let file = read(&self.docker, id, LIMITS).await?;
        let remote = postgres_port(stored, instance, POOLER_PORT)?;
        let admin = postgres_admin(stored, instance)?;
        let loaded = self.forwarded(remote, async |port| pooler::active(port, admin, file.as_deref()).await).await?;
        Ok(Some(loaded.is_some()))
    }

    async fn extensions(&self, instance: &Name, stored: &zirbana_state::Instance, databases: &BTreeMap<&str, ExtensionRequest<'_>>) -> Result<BTreeMap<String, Vec<ExtensionChange>>, DeploymentError> {
        if databases.values().all(|requested| requested.extensions.is_empty()) {
            return Ok(BTreeMap::new());
        }
        let admin = postgres_admin(stored, instance)?;
        let remote = postgres_port(stored, instance, PORT)?;
        self.forwarded(remote, async |port| extension_changes(port, admin, databases, self.bound).await).await
    }

    async fn forwarded<T, E>(&self, remote: NonZero<u16>, query: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, DeploymentError>
    where DeploymentError: From<E> {
        let tunnel = self.connection.listen(remote).await?;
        let port = NonZero::new(tunnel.address().port()).ok_or_else(|| io::Error::from(io::ErrorKind::AddrNotAvailable))?;
        let changes = query(port).await;
        let release = tunnel.close().await;
        let changes = changes?;
        release?;
        Ok(changes)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub(crate) async fn rollout(
        &mut self,
        project: &Project,
        placement: &Placement,
        settings: &BTreeMap<String, Setting>,
        machines: &BTreeMap<Name, Connection>,
        state: &EnvironmentState,
        bound: NonZero<usize>,
    ) {
        let managed = placement.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machine { member, on } = &instance.placed.form else { return None };
            form(instance.category, *member)?;
            let host = self.machines.get(on.name())?.host.as_ref()?;
            matches!(host.docker, ssh::Docker::Available { .. }).then_some((on.name(), [(instance, *member)]))
        });
        let grouped = zirbana_document::grouped::<_, _, Vec<_>>(managed);
        let results = stream::iter(grouped)
            .map(async |(machine, instances)| {
                let available = async {
                    let connection = machines.get(machine).ok_or_else(|| DeploymentError::Unplaced { environment: machine.clone() })?;
                    let docker = dialed(connection)?;
                    let observed = observe_project(&docker, project, bound).await?;
                    let host = Machine { project, connection, state, settings, docker, observed, bound };
                    let results =
                        stream::iter(instances).map(async |(instance, member)| (instance.name().clone(), host.service(instance, member).await)).buffered(bound.get()).collect::<Vec<_>>().await;
                    Ok::<_, DeploymentError>(results)
                }
                .await;
                (machine, available)
            })
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await;
        for (machine, services) in results {
            match services {
                Err(error) => self.failures.push(format!("{machine}: {}", Report::new(error))),
                Ok(services) => {
                    let (plans, errors): (BTreeMap<_, _>, Vec<_>) = services
                        .into_iter()
                        .map(|(id, service)| match service {
                            Ok(observation) => Ok((id, observation)),
                            Err(error) => Err(format!("{machine}/{id}: {}", Report::new(error))),
                        })
                        .partition_result();
                    self.failures.extend(errors);
                    if let Some(target) = self.machines.get_mut(machine) {
                        target.services = plans;
                    }
                }
            }
        }
    }
}
