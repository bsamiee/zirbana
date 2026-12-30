use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::nebts;
use serde_json::Value;
use tokio::time::Instant;
use zirbana::cluster::{Cluster, Distribution};
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_kubernetes::proposal::Finding;
use zirbana_kubernetes::versions::Rollout;
use zirbana_kubernetes::{KubernetesError, Namespace, NamespaceStatus};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use super::k3s;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::errors::{both, refused};
use crate::machines::connections::Connections;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::propose;
use crate::state::volumes::NamedStorage;
use crate::state::work::clusters::{ClusterDetails, ClusterTokens};
use crate::state::work::routes::Publication;
use crate::state::work::workloads::TaskRun;
use crate::state::work::{self, Infrastructure, Resource};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Contents {
    pub programs: Vec<Rollout>,
    pub lost: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

pub(crate) async fn observe(connections: &Connections<'_>, cluster: &Cluster, state: &Snapshot) -> Result<(ResourceObservation, Option<Contents>), DeploymentError> {
    let is_ours = cluster.k3s().is_some();
    if is_ours && state.outputs::<work::clusters::Cluster>(&(&cluster.id).into()).is_none() {
        return Ok((ObservedState::Absent.into(), None));
    }
    let silent = |failure: DeploymentError| {
        tracing::warn!(cluster = %cluster.id, error = %Report::new(failure), "does not answer, so `apply` looks after its members first");
        Ok((ObservedState::Differs(nebts! { "server".to_owned() }).into(), None))
    };
    let namespace = match connections.namespace(cluster, None).await {
        Err(failure) if is_ours => return silent(failure),
        connected => connected?,
    };
    match read(connections, cluster, &namespace, state).await {
        Err(failure) if is_ours && matches!(failure.class(), FailureClass::Unavailable | FailureClass::Retry) => silent(failure),
        read => read.map(|(observation, contents)| (observation, Some(contents))),
    }
}

async fn read(connections: &Connections<'_>, cluster: &Cluster, namespace: &Namespace, state: &Snapshot) -> Result<(ResourceObservation, Contents), DeploymentError> {
    let address = Address::from(&cluster.id);
    let recorded = state.outputs::<work::clusters::Cluster>(&address);
    let (server, status) = (namespace.cluster().server().to_string(), namespace.observe().await?);
    let found = status.as_ref().map(|status| status.uid.as_str());
    let is_elsewhere = |held: &&ClusterDetails| (held.server.as_str(), held.namespace.as_str()) != (server.as_str(), namespace.name()) && found != Some(held.uid.as_str());
    if let Some(ClusterDetails { server, namespace, .. }) = recorded.filter(is_elsewhere)
        && let Some(held) = state.placed_in(&cluster.id).into_iter().next()
    {
        return Err(refused(
            &address,
            format!("still has {held} in namespace `{namespace}` at {server}, which this declaration no longer names. State the former one again and remove what it holds first"),
        ));
    }
    admitted(&address, cluster, namespace, status.as_ref()).await?;
    propose(connections, cluster, state).await?;
    let contents = contents(namespace, &cluster.id, state).await?;
    let present = |uid: Option<&str>| Reading::from(uid.map(Value::from));
    let fields = Field::compared("namespace", [Reading::Unknown, recorded.map_or(Reading::Unknown, |held| present(Some(&held.uid))), present(found)]);
    let state = match (found, recorded) {
        (None, _) => ObservedState::Absent,
        (Some(uid), Some(held)) if held.uid != uid => ObservedState::Differs(nebts! { "namespace".to_owned() }),
        (Some(_), Some(held)) if held.server != server => ObservedState::Differs(nebts! { "server".to_owned() }),
        (Some(_), _) => ObservedState::Current,
    };
    Ok((ResourceObservation { fields: BTreeMap::from([(None, fields.into_iter().filter(Field::is_drifted).collect())]), ..state.into() }, contents))
}

async fn contents(namespace: &Namespace, cluster: &Id<{ Kind::Cluster }>, state: &Snapshot) -> Result<Contents, DeploymentError> {
    let held = state.volumes.named.iter().filter_map(|(id, volume)| match &volume.storage {
        NamedStorage::Cluster { cluster: on, uid } if on == cluster => Some((Address::from(id), volume.volume.as_str(), uid)),
        _ => None,
    });
    let claims = held.map(async |(volume, name, uid)| {
        let reason = match namespace.claim(name).await? {
            Some(claim) if claim.uid == *uid => None,
            Some(_) => Some(format!("claim {name} in {cluster} is not the one that held its data, as somebody made another one under that name")),
            None => Some(format!("claim {name} in {cluster} is gone, and its data with it")),
        };
        Ok::<_, KubernetesError>(reason.map(|reason| (volume, reason)))
    });
    let (programs, lost) = tokio::join!(namespace.versions(), join_all(claims));
    let lost = DeploymentError::collected(lost.into_iter().map(|claim| claim.map_err(DeploymentError::from)));
    let (programs, lost) = both(programs.map_err(DeploymentError::from), lost)?;
    Ok(Contents { programs, lost: lost.into_iter().flatten().collect() })
}

async fn admitted(address: &Address, cluster: &Cluster, namespace: &Namespace, status: Option<&NamespaceStatus>) -> Result<(), DeploymentError> {
    let name = namespace.name();
    match (&cluster.namespace, status) {
        (Some(_), None) => Err(refused(address, format!("has no namespace `{name}`. Create it there, or leave out `namespace` for one of this environment alone"))),
        (Some(_), Some(NamespaceStatus { is_ending: true, .. })) => Err(DeploymentError::reported(FailureClass::Unavailable, format!("the cluster is removing namespace `{name}`"))),
        (Some(_), Some(_)) => Ok(()),
        (None, Some(NamespaceStatus { owner, .. })) if owner.as_ref() != Some(namespace.owner()) => {
            let owner = owner.as_ref().map_or_else(|| "somebody else".to_owned(), |owner| format!("{} of {}", owner.project(), owner.manager()));
            Err(refused(address, format!("has a namespace `{name}` that belongs to {owner}. State it as `namespace` to use it, or rename this environment")))
        }
        (None, _) => {
            let missing = namespace.propose().await?.into_iter().filter(Finding::prevents_start).join("\n");
            missing.is_empty().ok_or_else(|| refused(address, format!("takes no namespace `{name}` from this login:\n{missing}")))
        }
    }
}

// --- [APPLICATION]

pub(crate) async fn converge(
    (connections, connectivity): (&Connections<'_>, Option<&Connectivity<'_>>),
    claim: &Claim,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = step.change.address.clone();
    let cluster = connections.environment.clusters.iter().find(|cluster| Address::from(&cluster.id) == address).ok_or_else(|| refused(&address, "has no recorded declaration"))?;
    let (members, tokens, snapshots) = match (&cluster.distribution, connectivity) {
        (Distribution::Kubernetes(_), _) => (BTreeMap::new(), ClusterTokens::default(), Vec::new()),
        (Distribution::K3s(_), Some(connectivity)) => Box::pin(k3s::converge(connectivity, connections, claim, cluster, step)).await?,
        (Distribution::K3s(_), None) => return Err(refused(&address, "is installed by `apply` alone")),
    };
    let deadline = Instant::now() + step.remaining()?;
    let providing = async {
        let namespace = connections.namespace(cluster, Some(claim)).await?;
        if cluster.namespace.is_none() {
            namespace.create(deadline).await?;
        }
        let status = namespace.observe().await?.ok_or_else(|| refused(&address, format!("has no namespace `{}`. Create it there, or leave out `namespace`", namespace.name())))?;
        Ok::<_, DeploymentError>(ClusterDetails { server: namespace.cluster().server().to_string(), namespace: namespace.name().to_owned(), uid: status.uid, members, recovery: None, snapshots })
    };
    let details = step.bounded(providing).await??;
    Ok(work::clusters::Cluster::complete(details, tokens))
}

// --- [REMOVAL]

pub(crate) async fn remove(connections: &Connections<'_>, claim: &Claim, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let id = Id::<{ Kind::Cluster }>::try_from(&step.change.address).map_err(|error| refused(&step.change.address, error.to_string()))?;
    let state = claim.state();
    let declared = iter::chain(Some(connections.environment), state.declared.as_deref()).flat_map(|environment| &environment.clusters).find(|cluster| cluster.id == id);
    if declared.is_some_and(|cluster| cluster.k3s().is_some()) {
        Box::pin(k3s::remove(connections, claim, &id, step)).await?;
        return Ok(Outputs::default());
    }
    let uid = state.outputs::<work::clusters::Cluster>(&step.change.address).map(|details| details.uid.as_str());
    if declared.is_none_or(|cluster| cluster.namespace.is_none()) {
        let deadline = Instant::now() + step.remaining()?;
        let ending = async {
            let namespace = connections.namespace_on(&id, &state, Some(claim)).await?;
            match namespace.observe().await? {
                Some(status) if status.owner.as_ref() == Some(namespace.owner()) && uid.is_none_or(|uid| uid == status.uid) => Ok::<_, DeploymentError>(namespace.terminate(deadline).await?),
                Some(_) | None => Ok(()),
            }
        };
        step.bounded(ending).await??;
    }
    Ok(Outputs::default())
}

// --- [CONTENTS]

impl Snapshot {
    pub(crate) fn placed_in(&self, cluster: &Id<{ Kind::Cluster }>) -> BTreeSet<Address> {
        let target = ComputeTarget::from(cluster.clone());
        let copies = self.replicas.iter().filter(|(_, replicas)| replicas.present().any(|member| member.on == target)).map(|(process, _)| process.clone());
        let tasks = self.records.iter().filter(|(_, record)| TaskRun::latest(record).is_some_and(|run| run.exit.is_none() && run.target.as_ref() == Some(&target))).map(|(task, _)| task.clone());
        let volumes = self.volumes.named.iter().filter(|(_, volume)| matches!(&volume.storage, NamedStorage::Cluster { cluster: on, .. } if on == cluster)).map(|(volume, _)| volume.into());
        copies.chain(tasks).chain(volumes).collect()
    }

    pub(crate) fn recorded_in(&self, cluster: &Id<{ Kind::Cluster }>) -> BTreeSet<Address> {
        let target = ComputeTarget::from(cluster.clone());
        let copies = self.replicas.iter().filter(|(_, replicas)| replicas.stands_on(&target)).map(|(process, _)| process.clone());
        let led = self.led_into(cluster).map(|(workload, _)| workload);
        copies.chain(led).chain(self.placed_in(cluster)).collect()
    }

    pub(crate) fn forget_cluster(&mut self, cluster: &Id<{ Kind::Cluster }>) {
        let target = ComputeTarget::from(cluster.clone());
        let volumes = self.placed_in(cluster).into_iter().filter(|held| held.kind() == Kind::Volume).collect::<BTreeSet<_>>();
        self.records.retain(|address, _| !volumes.contains(address));
        self.volumes.named.retain(|volume, _| !volumes.contains(&Address::from(volume)));
        for replicas in self.replicas.values_mut() {
            replicas.members.retain(|_, member| member.on != target);
            replicas.places.remove(&target);
        }
        let publications =
            mem::take(&mut self.publications).into_iter().map(|(address, publication)| (address, Publication { clusters: publication.clusters.clone().without(cluster), ..publication }));
        self.publications = publications.filter(|(_, publication)| !publication.is_empty()).collect();
    }
}
