use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::ports::lasting;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_placement::dependencies::Dependencies;
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_postgres::replication;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_ssh::forwarding::Listener;
use zirbana_ssh::{Client, SshError};

use super::ServiceTarget;
use crate::DeploymentError;
use crate::state::Claim;
use crate::state::record::{Cluster, Engine, Location, assign_ports};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installing {
    pub(super) name: Name,
    pub(super) machine: Option<Id<{ Kind::Machine }>>,
    pub(super) postgres: Option<(docker::Configuration, Installation)>,
    pub(super) has_certificate: bool,
}

#[derive(Default)]
pub(crate) struct OperationPart {
    pub(super) container: String,
    pub(super) outputs: Outputs<Infrastructure>,
    pub(crate) server: Option<Installing>,
    pub(crate) failures: Vec<DeploymentError>,
}

pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) parts: BTreeMap<Address, OperationPart>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operations {
    pub(crate) fn of(self, is_included: impl Fn(&Address) -> bool) -> Result<Self, DockerError> {
        let Self { plan, parts } = self;
        let plan = plan.select(|container| owner(&parts, container).is_none_or(&is_included))?;
        Ok(Self { plan, parts: parts.into_iter().filter(|(owner, _)| is_included(owner)).collect() })
    }

    pub(super) fn separated(self) -> Vec<Self> {
        let Self { plan, mut parts } = self;
        let started = plan.separate().into_iter().map(|plan| {
            let changing = plan.containers().map(str::to_owned).collect::<BTreeSet<_>>();
            Self { plan, parts: parts.extract_if(.., |_, part| changing.contains(&part.container)).collect() }
        });
        let started = started.collect::<Vec<_>>();
        started.into_iter().chain(parts.into_iter().map(|idle| Self { plan: Plan { .. }, parts: BTreeMap::from([idle]) })).collect()
    }
}

pub(crate) fn owner<'part>(parts: &'part BTreeMap<Address, OperationPart>, container: &str) -> Option<&'part Address> {
    parts.iter().find(|(_, part)| part.container == container).map(|(owner, _)| owner)
}

// --- [EXECUTION]

pub(crate) fn unmounted(step: &Step<'_, Infrastructure, DeploymentError>, dependencies: &Dependencies) -> BTreeSet<Address> {
    let unavailable = step.incomplete();
    dependencies.links().iter().filter(|link| link.to.kind() == Kind::Volume && unavailable.contains(&link.to)).map(|link| link.from.clone()).collect()
}

pub(crate) fn part(owner: &Address) -> Address { if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() } }

pub(crate) fn settle(step: &Step<'_, Infrastructure, DeploymentError>, owner: &Address, result: Result<(), DeploymentError>) { step.settle_part(&part(owner), result.map(|()| Outputs::default())); }

// --- [RECORDS]

impl Installing {
    pub(crate) async fn record(self, docker: &ProjectClient, claim: &Claim, replicating: Option<&Claim>) -> Result<(), DeploymentError> {
        let Self { name, machine: on, postgres, has_certificate } = self;
        let (state, unit, machine) = (claim.state(), docker.project.container_name(&name), on.as_ref().map(Id::name));
        let stored = state.services.member(&name, machine)?;
        let reloading = postgres.map(async |(configuration, installation)| {
            ServiceTarget { docker, stored }.postgres()?.reload(&configuration).await?;
            let system = match stored.instance.cluster().and_then(|cluster| cluster.system) {
                Some(system) => system,
                None => docker::identity(docker, &unit, "postgres").await?.system,
            };
            Ok::<_, DeploymentError>(Cluster { installation, system: Some(system) })
        });
        let cluster = OptionFuture::from(reloading).await.transpose()?;
        let system = cluster.as_ref().and_then(|cluster| cluster.system);
        let recording = claim.update(|next| {
            let Some(held) = next.services.instances.get_mut(&name) else { return };
            if let Some((ownership, cluster)) = held.ownership.as_deref_mut().zip(cluster) {
                ownership.engine = Engine::Postgres(Some(cluster));
            }
            held.members.get_mut(&Location::from(on.as_ref())).into_iter().for_each(|member| member.has_certificate = has_certificate);
        });
        recording.await?;
        let updated = claim.state();
        let current = updated.services.member(&name, machine)?;
        let beginning = replicating.zip(on.as_ref()).zip(system).filter(|_| updated.replication(&name).is_none()).map(async |((replicating, on), system)| {
            let member = docker::sample::<replication::Member>(docker, &unit).await?;
            let writing = (member.is_writer() && member.position.system == system).then(|| replicating.begin_replication(current.instance.address(&name), on, member.position));
            Ok::<_, DeploymentError>(OptionFuture::from(writing).await.transpose()?)
        });
        OptionFuture::from(beginning).await.transpose()?;
        let saving = current.instance.keeps_data().then(|| super::access::keep(docker, &updated, current));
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
