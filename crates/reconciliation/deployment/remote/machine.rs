use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use bollard::models::DeviceRequest;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use zirbana_docker::container::PartLifetime;
use zirbana_docker::endpoint::{Daemon, Docker, dialed, observe_daemon};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::Project;
use zirbana_docker::rollout::observe_project;
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::identity::{Id, Kind, ProcessReference};
use zirbana_document::local::Container;
use zirbana_document::names::{Name, VariableName};
use zirbana_document::process::{Keep, Lifetime, Restart, Start};
use zirbana_image::acquisition::Image;
use zirbana_machine::error::MachineError;
use zirbana_machine::interfaces::Interface;
use zirbana_plan::scheduling::Evidence;
use zirbana_plan::instances::Instance;
use zirbana_plan::placement::Placement;
use zirbana_plan::error::{PlanError, ScheduleError};
use zirbana_plan::processes::Run;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::record::Record;

use crate::inventory::{demand, gpu_names, ssh};
use crate::services::{Services, apply_with_ports};
use crate::error::{DeploymentError, DriverError};
use crate::host::Host;

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct Work<'deployment> {
    pub project: &'deployment Project,
    pub document: &'deployment Document,
    pub environment: &'deployment Environment,
    pub host: &'deployment Host,
    pub runs: &'deployment [Run],
    pub images: &'deployment HashMap<Reference, Image>,
    pub bound: NonZero<usize>,
    pub secrets: &'deployment BTreeMap<String, SecretString>,
    pub native: bool,
    pub active: Option<Docker>,
}

#[derive(Default)]
pub(super) struct Admission {
    pub devices: BTreeMap<Name, BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>>,
    pub interfaces: BTreeMap<Name, Result<Vec<Interface>, Arc<MachineError>>>,
    pub failures: Vec<(Name, DeploymentError)>,
}

impl Work<'_> {
    pub(super) async fn admit(&self, placement: &Placement, endpoints: &BTreeMap<Name, (Connection, Docker, Daemon)>) -> Admission {
        let selected = |name: &Name| {
            placement
                .processes
                .iter()
                .filter_map(move |run| {
                    let count = run.on.iter().find_map(|(machine, count)| (machine.name() == name).then_some(count.get()))?;
                    run.gpus.is_some().then_some((run, count))
                })
                .collect::<Vec<_>>()
        };
        let observed = stream::iter(endpoints)
            .map(async |(name, (connection, engine, _))| {
                let workloads = gpu_names(self.project, selected(name));
                (name, ssh::reached(connection, engine, self.project, &workloads, self.bound).await)
            })
            .buffer_unordered(self.bound.get())
            .collect::<BTreeMap<_, _>>()
            .await;
        let duplicate = demand::overlaps(observed.iter().filter_map(|(&name, settled)| Some((name, settled.as_ref().ok()?))));
        let shared = duplicate.flat_map(|(names, reason)| names.into_iter().map(move |name| (name.clone(), [reason.clone()])));
        let mut diagnostics = zirbana_document::error::grouped::<_, _, Vec<_>>(shared);
        let machines = observed.iter().filter_map(|(&name, result)| Some((name.clone(), result.as_ref().ok()?.limits()))).collect();
        let addresses = observed.iter().filter_map(|(&name, result)| Some((name.clone(), result.as_ref().ok()?.addresses().unwrap_or_default()))).collect();
        let evidence = Evidence { machines, addresses, ..Evidence::default() };
        match placement.admit(self.document, &evidence) {
            Ok(()) => {}
            Err(ScheduleError::Conflicts(conflicts)) =>
                for conflict in conflicts {
                    match conflict.machine() {
                        Some(machine) => diagnostics.entry(machine.clone()).or_default().push(conflict.to_string()),
                        None => endpoints.keys().for_each(|machine| diagnostics.entry(machine.clone()).or_default().push(conflict.to_string())),
                    }
                },
            Err(error) => endpoints.keys().for_each(|machine| diagnostics.entry(machine.clone()).or_default().push(error.to_string())),
        }
        let mut admitted = Admission::default();
        for (name, reached) in observed {
            let result = reached.and_then(|host| {
                let mut faults = diagnostics.remove(name).unwrap_or_default();
                if let ssh::Docker::Unavailable { error } = &host.docker {
                    faults.push(error.clone());
                }
                if let Some(ssh::Accelerators::Unavailable { error }) = &host.accelerators {
                    faults.push(error.clone());
                }
                let devices = match faults.as_slice() {
                    [] => claims(self.project, selected(name), host.accelerators)?,
                    _ => return Err(DeploymentError::Unsupported { target: name.clone(), reason: faults.join(", ") }),
                };
                Ok((devices, host.connectivity))
            });
            match result {
                Ok((devices, interfaces)) => {
                    admitted.devices.insert(name.clone(), devices);
                    admitted.interfaces.insert(name.clone(), interfaces);
                }
                Err(error) => admitted.failures.push((name.clone(), error)),
            }
        }
        admitted
    }
}

fn claims<'placement>(
    project: &Project,
    selected: impl IntoIterator<Item = (&'placement Run, usize)>,
    accelerators: Option<ssh::Accelerators>,
) -> Result<BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>, DeploymentError> {
    match accelerators {
        Some(ssh::Accelerators::Available { mut inventory, predecessors, .. }) => selected
            .into_iter()
            .flat_map(|(run, copies)| (1..=copies).filter_map(move |replica| Some((run, NonZero::new(replica)?, run.gpus?))))
            .map(|(run, replica, devices)| {
                let native = (!run.once.is_task()).then(|| crate::application::process::process_name(project, run.process.app.name(), &run.process.process, Some(replica)));
                let prior = native.as_ref().and_then(|name| predecessors.get(name)).map(String::as_str);
                let claimed = inventory.claim(prior, devices).map_err(DriverError::from)?;
                Ok(((run.process.clone(), replica), claimed))
            })
            .collect(),
        Some(ssh::Accelerators::Unavailable { .. }) | None => Ok(BTreeMap::new()),
    }
}

pub(super) struct Outcome {
    pub connection: Connection,
    pub docker: Docker,
    pub daemon: Daemon,
    pub values: BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub created_databases: BTreeSet<(Name, String)>,
    pub failures: Vec<DeploymentError>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Target {
    pub instances: Vec<Instance>,
    pub containers: Vec<Container<Keep<Start, Restart, NonZero<u16>>>>,
}

impl Target {
    pub(super) async fn prepare(
        &self,
        (id, (reached, docker, daemon)): (&Id<{ Kind::Machine }>, (Connection, Docker, Daemon)),
        services: Services<'_>,
        work: &mut Work<'_>,
        ingress: crate::ingress::ContainerScope<'_>,
        private: Option<&crate::network::connectivity::Publications>,
        devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
        state: &mut EnvironmentState,
        lock: &mut EnvironmentLock<'_>,
    ) -> Result<Outcome, DeploymentError> {
        let containers = &self.containers;
        let Work { project, host, bound, images, .. } = *work;
        let parts = services.names().cloned().collect::<Vec<_>>();
        work.active = Some(docker.clone());
        zirbana_docker::group::recover_groups(&docker, project).await?;
        if containers.iter().any(|unit| matches!(unit.lifetime, Lifetime::Expiring { .. })) {
            super::daemons::install(&reached, id, &host.engine).await?;
        }
        state.volumes.extend(services.volumes().map(|volume| (volume.clone(), id.name().clone())));
        let preserved = state.record.clone();
        let drawing = async |engine: &Docker, machine: &Daemon, refused: &BTreeSet<NonZero<u16>>, previous: Record| {
            let mut reservations = Vec::new();
            let prepared = async {
                let observed = observe_project(engine, project, bound).await?;
                let mut record = services.credentials(previous, &observed)?;
                for (name, port) in services.ports() {
                    let instance = record.instances.entry(name.clone()).or_default();
                    if instance.ports.get(&port).is_none_or(|held| refused.contains(held)) {
                        let reserved = reached.reserve().await?;
                        instance.ports.insert(port, reserved.port());
                        reservations.push(reserved);
                    }
                }
                state.record = record.clone();
                lock.save(state).await?;
                let changes = services.changes(&record, host, (engine, machine), (containers, Some(ingress), private), observed, PartLifetime::Durable, Some(images)).await?;
                Ok((record, changes))
            }
            .await;
            after_close(prepared, reservations.into_iter().map(zirbana_ssh::forward::Forward::close), bound).await
        };
        let applied = apply_with_ports(&docker, &daemon, &parts, bound, preserved, drawing).await?;
        state.record = applied.record;
        lock.save(state).await?;
        applied.effects?;
        let mut tunnels = Vec::new();
        let reconciled = async {
            let mut managed = Record::default();
            for name in &parts {
                let mut stored = state.record.instances.get(name).cloned().ok_or_else(|| PlanError::Unrecorded { instance: name.clone() })?;
                for published in stored.ports.values_mut() {
                    let tunnel = reached.listen((Ipv4Addr::LOCALHOST, published.get()).into()).await?;
                    *published = tunnel.port();
                    tunnels.push(tunnel);
                }
                managed.instances.insert(name.clone(), stored);
            }
            Ok::<_, DeploymentError>(services.reconcile(&docker, &managed).await)
        }
        .await;
        let releases = tunnels.into_iter().map(zirbana_ssh::forward::LocalForward::close);
        let services = match reconciled {
            Ok(services) => services,
            Err(error) => return after_close(Err(error), releases, bound).await,
        };
        let closed = after_close(Ok(()), releases, bound).await;
        let failures = services.failures.into_iter().map(DeploymentError::Driver).chain(closed.err()).collect();
        work.active = None;
        Ok(Outcome { connection: reached, docker, daemon, values: BTreeMap::new(), devices, created_databases: services.created, failures })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn engine(connection: Connection) -> Result<(Connection, Docker, Daemon), DeploymentError> {
    let docker = dialed(&connection)?;
    match observe_daemon(&docker).await {
        Ok(daemon) => Ok((connection, docker, daemon)),
        Err(error) => {
            let preparation = zirbana_machine::baseline::Baseline::observe(&connection).await.map_err(DriverError::from)?.preparation();
            if preparation.changes().is_empty() {
                return Err(error.into());
            }
            let installed = preparation.apply(connection).await.map_err(DriverError::from)?;
            let provisioned = dialed(&installed)?;
            let daemon = observe_daemon(&provisioned).await?;
            Ok((installed, provisioned, daemon))
        }
    }
}

async fn after_close<T>(result: Result<T, DeploymentError>, releases: impl IntoIterator<Item = impl Future<Output = Result<(), SshError>>>, bound: NonZero<usize>) -> Result<T, DeploymentError> {
    let failed = stream::iter(releases).buffered(bound.get()).filter_map(async |answer| answer.err().map(DockerError::from).map(DriverError::from)).collect::<Vec<_>>().await;
    match (result, NEVec::try_from_vec(failed)) {
        (Ok(value), None) => Ok(value),
        (Ok(_), Some(errors)) => Err(DeploymentError::Driver(errors)),
        (Err(error), closed) => {
            closed.into_iter().flatten().for_each(|failure| tracing::error!(%failure, "could not close a machine's SSH forward"));
            Err(error)
        }
    }
}
