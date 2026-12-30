use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::containers::Container;
use zirbana_docker::ports::lasting;
use zirbana_docker::projects::plan::{Applied, Plan};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::dependencies::Dependencies;
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_postgres::replication;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_ssh::forwarding::Listener;
use zirbana_ssh::{Client, SshError};

use super::ServiceTarget;
use crate::state::record::{Cluster, Engine, Location, Member, assign_ports};
use crate::state::release::Replica;
use crate::state::replication::ReplicationClaim;
use crate::state::volumes::{AnonymousVolume, MountPoint};
use crate::state::work::servers::Server;
use crate::state::work::workloads::Containers;
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installing {
    pub(super) name: Name,
    pub(super) machine: Option<Id<{ Kind::Machine }>>,
    pub(super) postgres: Option<(docker::Configuration, Installation)>,
    pub(super) has_certificate: bool,
    pub(super) volumes: BTreeMap<String, String>,
}

pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) prepared: BTreeMap<Address, Outputs<Infrastructure>>,
    pub(crate) instances: BTreeMap<Address, Installing>,
    pub(crate) units: BTreeMap<String, Address>,
    pub(crate) ports: BTreeMap<Address, NonZero<u16>>,
    pub(crate) unread: Vec<(Address, DeploymentError)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operations {
    pub(crate) fn record(&self, claim: &Claim, machine: Option<&Id<{ Kind::Machine }>>, Snapshot { volumes, checkout, .. }: &mut Snapshot) {
        checkout.iter_mut().for_each(|checkout| checkout.ports.extend(self.ports.clone()));
        let mounted = self.instances.iter().filter(|(owner, _)| claim.writes(owner)).flat_map(|(owner, held)| held.volumes.iter().map(move |(path, volume)| (owner, path, volume)));
        mounted.for_each(|(owner, path, volume)| {
            let replica = Replica { owner: owner.clone(), target: machine.cloned().map(ComputeTarget::Machine), number: None };
            volumes.anonymous.entry(MountPoint { replica, path: path.clone() }).or_insert_with(|| AnonymousVolume { volume: volume.clone(), created: None });
        });
    }

    pub(crate) fn of(self, is_included: impl Fn(&Address) -> bool) -> Result<Self, DockerError> {
        let Self { plan, prepared, instances, units, ports, unread } = self;
        Ok(Self {
            plan: plan.select(|resource| units.get(resource.name()).is_none_or(&is_included))?,
            prepared: prepared.into_iter().filter(|(address, _)| is_included(address)).collect(),
            instances: instances.into_iter().filter(|(address, _)| is_included(address)).collect(),
            units: units.into_iter().filter(|(_, owner)| is_included(owner)).collect(),
            ports: ports.into_iter().filter(|(owner, _)| is_included(owner)).collect(),
            unread: unread.into_iter().filter(|(owner, _)| is_included(owner)).collect(),
        })
    }

    fn separated(self) -> Vec<(BTreeSet<Address>, Self)> {
        let Self { plan, mut prepared, mut instances, mut units, mut ports, mut unread } = self;
        let project = plan.project.clone();
        let parts = plan.separate(|resource| units.get(resource.name()).cloned());
        let started = parts.iter().flat_map(|(owners, _)| owners).collect::<BTreeSet<_>>();
        let idle = units.values().chain(unread.iter().map(|(owner, _)| owner)).filter(|owner| !started.contains(owner)).cloned().collect::<BTreeSet<_>>();
        let parts = parts.into_iter().chain(idle.into_iter().map(|owner| (BTreeSet::from([owner]), Plan { project: project.clone(), .. })));
        let groups = parts.map(|(owners, part)| {
            let operations = Self {
                plan: part,
                prepared: prepared.extract_if(.., |address, _| owners.contains(address)).collect(),
                instances: instances.extract_if(.., |address, _| owners.contains(address)).collect(),
                units: units.extract_if(.., |_, owner| owners.contains(owner)).collect(),
                ports: ports.extract_if(.., |owner, _| owners.contains(owner)).collect(),
                unread: unread.extract_if(.., |(owner, _)| owners.contains(owner)).collect(),
            };
            (owners, operations)
        });
        groups.collect()
    }
}

// --- [EXECUTION]

pub(crate) fn unmounted(step: &Step<'_, Infrastructure, DeploymentError>, dependencies: &Dependencies) -> BTreeSet<Address> {
    let unavailable = step.incomplete();
    dependencies.links().iter().filter(|link| link.to.kind() == Kind::Volume && unavailable.contains(&link.to)).map(|link| link.from.clone()).collect()
}

pub(crate) async fn start(
    docker: &Docker,
    project: &Project,
    bound: NonZero<usize>,
    refused: &BTreeSet<NonZero<u16>>,
    prepare: impl AsyncFn(&BTreeSet<NonZero<u16>>, Option<&BTreeSet<Address>>) -> Result<Operations, DeploymentError>,
    (claim, replicating): (&Claim, Option<ReplicationClaim<'_>>),
    step: &Step<'_, Infrastructure, DeploymentError>,
) -> Result<(), DeploymentError> {
    let prepared = prepare(refused, None).await?;
    let starting = stream::iter(prepared.separated()).map(async |(owners, mut operations)| {
        let mut taken = refused.clone();
        let Applied { completed, failed, withheld } = loop {
            let progress = docker.advance_plan(operations.plan.clone(), bound, async |_: &[Container]| Ok::<_, DockerError>(())).await;
            let occupied = progress.failed.iter().map(|(_, error)| match error {
                DockerError::PortAllocated { port, .. } if !taken.contains(port) => Some(*port),
                _ => None,
            });
            let occupied = occupied.collect::<Option<BTreeSet<_>>>().unwrap_or_default();
            let state = claim.state();
            let holders = state.services.instances.iter().filter(|(_, held)| held.members.values().flat_map(Member::listening).any(|(_, port)| occupied.contains(&port)));
            let containers = state.checkout.iter().flat_map(|checkout| &checkout.ports).filter(|(_, port)| occupied.contains(port)).map(|(container, _)| container.clone());
            let mut redrawn = holders.map(|(name, held)| held.address(name)).chain(containers).collect::<BTreeSet<_>>();
            if redrawn.is_empty() {
                break progress;
            }
            redrawn.extend(owners.iter().cloned());
            taken.extend(occupied);
            operations = prepare(&taken, Some(&redrawn)).await?.of(|owner| owners.contains(owner))?;
        };
        let running = operations.instances.iter().filter_map(|(owner, instance)| {
            let own = completed.iter().filter(|(resource, _)| matches!(resource, zirbana_docker::Resource::Container(name) if operations.units.get(name) == Some(owner)));
            let own = own.map(|(resource, id)| (resource.name().to_owned(), id.clone())).collect();
            Some((owner.clone(), Server::complete(Containers(BTreeMap::from([(ComputeTarget::Machine(instance.machine.clone()?), own)])), ())))
        });
        operations.prepared.extend(running);
        let left = withheld.into_iter().map(|(resource, needs)| {
            let reason = format!("{resource} stays as it was, as it needs {}", needs.iter().format(", "));
            (resource, DeploymentError::reported(FailureClass::Unavailable, reason))
        });
        let stopped = failed.into_iter().map(|(resource, error)| (resource, error.into())).chain(left);
        let unstarted = stopped.map(|(resource, error)| (operations.units.get(resource.name()).cloned(), [error]));
        let unread = operations.unread.into_iter().map(|(owner, error)| (Some(owner), [error]));
        let mut failures = grouped::<_, _, Vec<DeploymentError>>(unstarted.chain(unread));
        let installed = operations.instances.into_iter().map(|(address, instance)| (Some(address), instance)).filter(|(owner, _)| !failures.contains_key(owner));
        let recording = stream::iter(installed).map(async |(owner, instance)| {
            let recorded = instance.record((docker, project, bound), claim, replicating).await;
            Ok::<_, DeploymentError>((owner, DeploymentError::contained(recorded)?.err()))
        });
        let recorded = recording.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>()?;
        recorded.into_iter().for_each(|(owner, error)| failures.entry(owner).or_default().extend(error));
        owners.iter().for_each(|address| {
            let result = DeploymentError::all(failures.remove(&Some(address.clone())).unwrap_or_default());
            step.settle_part(&part(address), result.map(|()| operations.prepared.remove(address).unwrap_or_default()));
        });
        DeploymentError::all(failures.into_values().flatten())
    });
    let started = starting.buffered(bound.get()).collect::<Vec<_>>().await;
    DeploymentError::all(started.into_iter().filter_map(Result::err))
}

pub(crate) fn part(owner: &Address) -> Address { if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() } }

pub(crate) fn settle(step: &Step<'_, Infrastructure, DeploymentError>, owner: &Address, result: Result<(), DeploymentError>) { step.settle_part(&part(owner), result.map(|()| Outputs::default())); }

// --- [RECORDS]

impl Installing {
    pub(crate) async fn record(self, (docker, project, bound): (&Docker, &Project, NonZero<usize>), claim: &Claim, replicating: Option<ReplicationClaim<'_>>) -> Result<(), DeploymentError> {
        let Self { name, machine: on, postgres, has_certificate, volumes } = self;
        let (state, unit, machine) = (claim.state(), project.container_name(&name), on.as_ref().map(Id::name));
        let stored = state.services.member(&name, machine)?;
        let postgres = postgres.map(async |(server, installation)| {
            ServiceTarget { docker, project, stored, bound }.postgres()?.reload(&server).await?;
            match stored.instance.cluster() {
                Some(cluster) if cluster.system.is_some() && cluster.installation == installation => Ok(()),
                recorded => {
                    let system = match recorded.and_then(|cluster| cluster.system) {
                        Some(system) => system,
                        None => docker::identity(docker, &unit, "postgres").await?.system,
                    };
                    claim
                        .update(|next| {
                            if let Some(held) = next.services.instances.get_mut(&name).and_then(|held| held.ownership.as_deref_mut()) {
                                held.engine = Engine::Postgres(Some(Cluster { installation, system: Some(system) }));
                            }
                            Ok::<_, DeploymentError>(())
                        })
                        .await
                }
            }
        });
        OptionFuture::from(postgres).await.transpose()?;
        if stored.member.has_certificate != has_certificate {
            let answering = claim.update(|next| {
                let member = next.services.instances.get_mut(&name).and_then(|held| held.members.get_mut(&Location::from(on.as_ref())));
                member.into_iter().for_each(|member| member.has_certificate = has_certificate);
                Ok::<_, DeploymentError>(())
            });
            answering.await?;
        }
        let updated = claim.state();
        let current = updated.services.member(&name, machine)?;
        let unrecorded = replicating.zip(on.as_ref()).filter(|_| matches!(current.instance.engine(), Some(Engine::Postgres(_))) && updated.replication(&name).is_none());
        let beginning = unrecorded.map(async |(replicating, on)| {
            let member = docker::sample::<replication::Member>(docker, &unit).await?;
            let is_writing = member.is_writer() && current.instance.cluster().and_then(|cluster| cluster.system) == Some(member.position.system);
            let writing = is_writing.then(|| replicating.begin(current.instance.address(&name), on, member.position));
            Ok::<_, DeploymentError>(OptionFuture::from(writing).await.transpose()?)
        });
        OptionFuture::from(beginning).await.transpose()?;
        let preserve = current.member.volume.as_ref().map(|source| &source.volume).or_else(|| volumes.values().next()).filter(|_| current.instance.keeps_data());
        let saving = preserve.map(async |volume| super::access::keep(docker, project, &updated, current, volume).await);
        OptionFuture::from(saving).await.transpose().map(drop)
    }
}

pub(crate) async fn assigned<Slot: Ord + Clone>(
    connection: &Client,
    recorded: &BTreeMap<Slot, NonZero<u16>>,
    wanted: impl IntoIterator<Item = Slot>,
    published: &BTreeSet<NonZero<u16>>,
    refused: &BTreeSet<NonZero<u16>>,
) -> Result<BTreeMap<Slot, NonZero<u16>>, DeploymentError> {
    let reserve = async |port: NonZero<u16>| match connection.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into()).await {
        Err(SshError::Forward { .. }) => Ok(None),
        reserved => reserved.map(Some),
    };
    let (assigned, reserved) = assign_ports(recorded, wanted, published, refused, lasting(&BTreeSet::new()), reserve).await?;
    let closed = join_all(reserved.into_iter().map(Listener::close)).await;
    DeploymentError::all(closed.into_iter().filter_map(Result::err).map(DeploymentError::from)).map(|()| assigned)
}
