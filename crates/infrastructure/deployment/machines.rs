use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use bollard::models::DeviceRequest;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use tokio::time::Instant;
use zirbana::app::process::{Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::Scope;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::containers::ports::published;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Change;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{GROUP, INSTALLER, Installation, RELEASE, prepare};
use zirbana_machine::facts::network::Interface;
use zirbana_machine::{Machine, MachineError};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::network::Routes;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::services::Instance;
use zirbana_registry::PinnedImage;
use zirbana_ssh::forwarding::Forward;
use zirbana_state::environment::Claim;
use zirbana_state::journal::Revision;

use crate::accounts::{AccountError, Accounts};
use crate::host::Host;
use crate::host::paths::{EngineHome, Location};
use crate::inventory::{demand, overlay_addresses, ssh};
use crate::record::{Deployed, Record};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::apply_with_ports;
use crate::{DeploymentError, DriverError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod bootstrap;
pub(crate) mod connections;
pub mod daemons;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Rollout<'deployment> {
    pub project: &'deployment Project,
    pub document: &'deployment Document,
    pub environment: &'deployment Environment,
    pub host: &'deployment Host,
    pub runs: &'deployment [Run],
    pub images: &'deployment HashMap<Reference, PinnedImage>,
    pub bound: NonZero<usize>,
    pub deadline: Instant,
    pub secrets: &'deployment BTreeMap<String, SecretString>,
    pub native: bool,
    pub unsettled: BTreeMap<Name, Docker>,
}

pub(crate) struct Admission {
    pub devices: BTreeMap<Name, BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>>,
    pub interfaces: BTreeMap<Name, Result<Vec<Interface>, Arc<MachineError>>>,
    pub routes: Routes,
    pub failures: Vec<(Name, DeploymentError)>,
}

impl Rollout<'_> {
    pub(crate) async fn admit(&self, placement: &Placement, endpoints: &BTreeMap<Name, (zirbana_ssh::Client, Docker, Daemon)>) -> Admission {
        let requested = placement.processes.iter().filter(|run| run.gpus.is_some()).flat_map(|run| run.on.iter().map(move |(machine, &copies)| (machine.name(), [(run, copies)])));
        let requested = grouped::<_, _, Vec<_>>(requested);
        let hosts = stream::iter(endpoints)
            .map(async |(name, (connection, engine, daemon))| {
                let workloads = ssh::GpuWorkloads::from_runs(self.project, requested.get(name).into_iter().flatten().copied());
                let host = Box::pin(ssh::reached(connection, engine, self.project, &workloads, self.bound)).await;
                (name, (workloads, host, daemon.info.id.as_deref()))
            })
            .buffer_unordered(self.bound.get())
            .collect::<BTreeMap<_, _>>();
        let overlay = OptionFuture::from(self.document.network.as_ref().filter(|_| !endpoints.is_empty()).map(async |network| {
            let accounts = Accounts::new(self.secrets, self.native);
            Ok::<_, AccountError>(accounts.mesh_peers(network)?.discover().try_collect::<Vec<_>>().await?)
        }));
        let (observed, peers) = tokio::join!(hosts, overlay);
        let live = observed.iter().filter_map(|(&name, (_, result, _))| Some((name, result.as_ref().ok()?)));
        let duplicate = demand::overlaps(live.clone());
        let shared = duplicate.flat_map(|(names, reason)| names.into_iter().map(move |name| (name.clone(), [reason.clone()])));
        let mut diagnostics = grouped::<_, _, Vec<_>>(shared);
        let machines = live
            .clone()
            .map(|(name, observation)| {
                let limits = observation.limits();
                (name.clone(), zirbana_placement::scheduling::Limits { available: limits.available && !diagnostics.contains_key(name), ..limits })
            })
            .collect();
        let addresses = live.filter_map(|(name, observation)| Some((name.clone(), observation.addresses()?))).collect();
        let verified_overlay = match peers.as_ref() {
            Some(Ok(peers)) => overlay_addresses(&addresses, peers),
            Some(Err(_)) | None => BTreeMap::new(),
        };
        let evidence = Evidence { machines, addresses, overlay_addresses: verified_overlay, ..Evidence::default() };
        let overlay_error = peers.as_ref().and_then(|outcome| outcome.as_ref().err());
        let (routes, accepted) = placement.admit(self.document, self.environment, &evidence);
        match accepted {
            Ok(()) => {}
            Err(PlanError::Conflicts(conflicts)) =>
                for conflict in conflicts {
                    let reason = match (&conflict, overlay_error) {
                        (PlacementConflict::Unreachable { .. }, Some(error)) => format!("{conflict}, overlay membership unavailable ({error})"),
                        _ => conflict.to_string(),
                    };
                    match conflict.machine() {
                        Some(machine) => diagnostics.entry(machine.clone()).or_default().push(reason),
                        None => endpoints.keys().for_each(|machine| diagnostics.entry(machine.clone()).or_default().push(reason.clone())),
                    }
                },
            Err(error) => endpoints.keys().for_each(|machine| diagnostics.entry(machine.clone()).or_default().push(error.to_string())),
        }
        let (admitted, failures): (Vec<_>, Vec<_>) = observed.into_iter().partition_map(|(name, (workloads, reached, daemon))| {
            reached
                .and_then(|host| {
                    let mut faults = diagnostics.remove(name).unwrap_or_default();
                    faults.extend(match host.docker {
                        ssh::Docker::Unavailable { error } => Some(error),
                        ssh::Docker::Available { id, .. } => (id.as_deref() != daemon).then(|| "Docker engine changed during machine admission".to_owned()),
                    });
                    faults.extend(match &host.accelerators {
                        Some(ssh::Accelerators::Unavailable { error }) => Some(error.clone()),
                        Some(ssh::Accelerators::Available { .. }) | None => None,
                    });
                    faults.is_empty().then_some(()).ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: faults.join(", ") })?;
                    let devices = match host.accelerators {
                        Some(ssh::Accelerators::Available { inventory, .. }) => workloads.claim(name, &inventory)?,
                        Some(ssh::Accelerators::Unavailable { .. }) | None => BTreeMap::new(),
                    };
                    Ok(((name.clone(), devices), (name.clone(), host.connectivity)))
                })
                .map_or_else(|error| itertools::Either::Right((name.clone(), error)), itertools::Either::Left)
        });
        let (devices, interfaces) = admitted.into_iter().unzip();
        Admission { devices, interfaces, routes, failures }
    }
}

pub(crate) struct Outcome {
    pub connection: zirbana_ssh::Client,
    pub docker: Docker,
    pub daemon: Daemon,
    pub values: BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub blocked: BTreeSet<Id<{ Kind::App }>>,
    pub failures: Vec<DeploymentError>,
    pub replaced: bool,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Target {
    pub instances: Vec<Instance>,
    pub containers: Vec<Container<Supervision<Start, Restart, NonZero<u16>>>>,
}

pub(crate) struct Allocation<'release> {
    pub ingress: crate::ingress::ContainerScope<'release>,
    pub private: Option<&'release crate::network::connectivity::Publications>,
    pub retain_others: bool,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub revision: Revision,
    pub hosted: BTreeSet<Id<{ Kind::App }>>,
}

impl Target {
    pub(crate) fn engine_scopes(
        &self,
        machine: &Id<{ Kind::Machine }>,
        daemons: &[zirbana::daemon::Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>],
        supervised: bool,
    ) -> BTreeSet<Scope> {
        let expiring = self.containers.iter().filter(|unit| matches!(unit.lifetime, Lifetime::Expiring { .. })).map(|_| Scope::System);
        let probed = daemons.iter().filter(|daemon| daemon.on == *machine && matches!(daemon.keep.ready, Some(Ready::Probe { .. }))).map(|daemon| daemon.scope);
        expiring.chain(probed).chain(supervised.then_some(Scope::System)).collect()
    }

    pub(crate) async fn prepare(
        &self,
        (id, (reached, docker, daemon)): (&Id<{ Kind::Machine }>, (zirbana_ssh::Client, Docker, Daemon)),
        services: Services<'_>,
        rollout: &Rollout<'_>,
        Allocation { ingress, private, retain_others, devices, revision, hosted }: Allocation<'_>,
        initial: Observation,
        claim: &mut Claim<'_, Deployed>,
    ) -> Result<Outcome, DeploymentError> {
        let containers = &self.containers;
        let Rollout { project, host, bound, images, .. } = *rollout;
        let parts = services.names().cloned().collect::<Vec<_>>();
        let mut initial = Some(initial);
        let preserved = claim.state().contents.record.clone();
        let mut replaced = false;
        let drawing = async |engine: &Docker, machine: &Daemon, refused: &BTreeSet<NonZero<u16>>, previous: Record| {
            let mut reservations = Vec::new();
            let prepared = async {
                let mut observed = match initial.take() {
                    Some(observed) => observed,
                    None => engine.observe_project(project, bound).await?,
                };
                observed.retain_others = retain_others;
                let mut record = services.credentials(previous, &observed)?;
                let mut unavailable = published(&observed.containers);
                unavailable.extend(refused.iter().copied());
                let local = claim.state().contents.volumes.iter().filter(|(_, assigned)| *assigned == id.name()).map(|(instance, _)| instance).chain(&parts);
                unavailable.extend(local.filter_map(|instance| record.instances.get(instance)).flat_map(|held| held.ports.values().copied()));
                let mut assigned = BTreeSet::new();
                for (name, port) in services.ports() {
                    let instance = record.instances.entry(name.clone()).or_default();
                    if instance.ports.get(&port).is_none_or(|held| refused.contains(held) || !assigned.insert(*held)) {
                        let allocated = loop {
                            let reserved = reached.forward_remote((Ipv4Addr::LOCALHOST, 0).into(), None).await?;
                            let candidate = reserved.port();
                            reservations.push(reserved);
                            if unavailable.insert(candidate) {
                                assigned.insert(candidate);
                                break candidate;
                            }
                        };
                        instance.ports.insert(port, allocated);
                    }
                }
                claim
                    .update(|state| {
                        state.contents.volumes.extend(services.volumes().map(|volume| (volume.clone(), id.name().clone())));
                        state.contents.record.clone_from(&record);
                        Ok::<_, DeploymentError>(())
                    })
                    .await?;
                let changes = services.changes(&record, (host, engine, machine), (containers, Some(ingress), private), observed, ServiceLifetime::Durable, Some(images)).await?;
                Ok((record, changes))
            }
            .await;
            let (record, changes) = after_close(prepared, reservations, bound).await?;
            replaced |= changes.plan.levels.iter().flatten().chain(&changes.plan.create).any(has_replacement);
            Ok((record, changes))
        };
        let (record, failed) = apply_with_ports((&docker, &daemon, project), &parts, bound, services.reserved_ports(), preserved, drawing).await?;
        claim
            .update(|state| {
                state.contents.record = record;
                Ok::<_, DeploymentError>(())
            })
            .await?;
        NEVec::try_from_vec(failed).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        let mut tunnels = Vec::new();
        let reconciled = async {
            let mut managed = Record::default();
            for name in &parts {
                let mut stored = claim.state().contents.record.instances.get(name).cloned().ok_or_else(|| PlanError::unrecorded(name))?;
                for published in stored.ports.values_mut() {
                    let tunnel = reached.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, published.get())).into()).await?;
                    *published = tunnel.port();
                    tunnels.push(tunnel);
                }
                managed.instances.insert(name.clone(), stored);
            }
            let state = &claim.state().contents;
            let omitted_receivers = crate::worker::unobserved_receivers(&state.record, |instance, _| state.volumes.get(instance) == Some(id.name()) && !managed.instances.contains_key(instance));
            let held = tokio::sync::Mutex::new(&mut *claim);
            let (created, failures) = services
                .reconcile(&docker, &managed, &omitted_receivers, async |instance, created| {
                    crate::application::seeds::intend(rollout.document, &self.instances, instance, created, revision, Some((&hosted, id)), *held.lock().await).await
                })
                .await?;
            let acknowledged =
                crate::application::seeds::acknowledge((&docker, project), rollout.document, &self.instances, (&created, failures.is_none()), Some((&hosted, id)), held.into_inner()).await;
            Ok::<_, DeploymentError>((failures, acknowledged))
        }
        .await;
        let (failures, acknowledged) = match reconciled {
            Ok(outcome) => outcome,
            Err(error) => return after_close(Err(error), tunnels, bound).await,
        };
        let closed = after_close(Ok(()), tunnels, bound).await;
        let failures = failures.into_iter().map(DeploymentError::Driver).chain(acknowledged.err()).chain(closed.err()).collect();
        Ok(Outcome { connection: reached, docker, daemon, values: BTreeMap::new(), devices, blocked: BTreeSet::new(), failures, replaced })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn has_replacement(change: &Change) -> bool {
    match change {
        Change::Replace { .. } | Change::Recreate { .. } => true,
        Change::Create(spec) => !spec.uploads.is_empty(),
        _ => false,
    }
}

pub(crate) async fn engine(connection: zirbana_ssh::Client) -> Result<(zirbana_ssh::Client, Docker, Daemon), DeploymentError> {
    let docker = Docker::connect(zirbana_docker::Host::from(&connection))?;
    match docker.daemon().await {
        Ok(daemon) => Ok((connection, docker, daemon)),
        Err(error) => {
            let machine = Machine::from(connection.clone());
            machine
                .while_locked(
                    &EngineHome::System.path(Location::InstallLock),
                    Privilege::Root,
                    async {
                        let mut machine = machine.clone();
                        let changes = Installation::observe(&machine, GROUP).await?.changes(&RELEASE);
                        if changes.is_empty() {
                            let daemon = docker.daemon().await.map_err(|_| error)?;
                            Ok((connection, docker, daemon))
                        } else {
                            prepare(&mut machine, &changes, &RELEASE, GROUP, async || INSTALLER.read(&reqwest::Client::new()).await).await.map_err(DriverError::from)?;
                            let client = machine.into_client().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?;
                            let prepared = Docker::connect(zirbana_docker::Host::from(&client))?;
                            let daemon = prepared.daemon().await?;
                            Ok((client, prepared, daemon))
                        }
                    },
                    DeploymentError::from,
                )
                .await
        }
    }
}

async fn after_close<T>(result: Result<T, DeploymentError>, forwards: Vec<Forward>, bound: NonZero<usize>) -> Result<T, DeploymentError> {
    let failed = stream::iter(forwards).map(Forward::close).buffered(bound.get()).filter_map(async |answer| answer.err().map(DeploymentError::from)).collect::<Vec<_>>().await;
    DeploymentError::cleaned(result, NEVec::try_from_vec(failed).map_or(Ok(()), |errors| Err(DeploymentError::observations(errors))))
}
