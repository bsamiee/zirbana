use core::iter;
use core::mem;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use itertools::Itertools;
use nonempty_collections::{NEVec, nebts};
use oci_spec::image::{Os, Platform};
use tokio::time::Instant;
use zirbana::app::{App, process::AppProcess};
use zirbana::cluster::{Cluster, Distribution, K3s, Kubernetes};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_kubernetes::proposal::Finding;
use zirbana_kubernetes::tasks::{Attempt, Progress};
use zirbana_kubernetes::versions::Rollout;
use zirbana_kubernetes::{Namespace, NamespaceStatus, Owner};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::platforms;

use crate::accounts::credentials::cluster_variable;
use crate::changes::observation::{Field, Reading, ResourceObservation};
use crate::definition::disclosure::Printable;
use crate::errors::{both, refused};
use crate::host::boxed;
use crate::host::ownership::{NAMESPACE, label, namespace_name, numbered_label, service_name};
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::volumes::{Place, StoredVolume, VolumeEntry, Volumes};
use crate::state::work::clusters::{ClusterDetails, ClusterIdentity};
use crate::state::work::routes::Publication;
use crate::state::work::workloads::TaskRun;
use crate::state::work::{self, Infrastructure};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod k3s;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Contents {
    pub programs: Vec<Rollout>,
    pub lost: BTreeMap<Address, String>,
}

impl Printable for Contents {}

pub(crate) struct Programs {
    pub namespace: Namespace,
    pub versions: Vec<(Option<Address>, Rollout)>,
    pub tasks: Vec<ProgramTask>,
}

pub(crate) struct ProgramTask {
    pub process: Option<Address>,
    pub attempt: Attempt,
    pub progress: Progress,
    pub is_latest: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

impl Operator<'_> {
    pub(crate) async fn namespace(&self, on: &Id<{ Kind::Cluster }>, state: &Snapshot) -> Result<Namespace, DeploymentError> { self.namespace_behind(None, on, state).await }

    pub(crate) async fn namespace_behind(&self, claim: Option<&Claim>, on: &Id<{ Kind::Cluster }>, state: &Snapshot) -> Result<Namespace, DeploymentError> {
        let declared = self.declared_cluster(on, state)?;
        let connected = self.cluster(declared).await?;
        let connected = match claim {
            Some(claim) => claim.fenced_cluster(connected),
            None => connected,
        };
        Ok(connected.namespace(namespace_name(&self.project, declared), Owner::new(NAMESPACE.to_string(), label(self.project.name.clone()))))
    }

    pub(crate) async fn platforms(&self, on: &Id<{ Kind::Cluster }>, state: &Snapshot) -> Result<Vec<Platform>, DeploymentError> {
        let nodes = match self.cluster(self.declared_cluster(on, state)?).await?.nodes().await {
            Err(failure) if failure.kind() == ErrorKind::PermissionDenied => Vec::new(),
            nodes => nodes?,
        };
        let platforms = nodes.iter().filter_map(|node| platforms::parse(&format!("{}/{}", node.system.operating_system, node.system.architecture)));
        Ok(platforms.filter(|platform| *platform.os() == Os::Linux).unique_by(|platform| platforms::display(platform).to_string()).collect())
    }

    fn declared_cluster<'known>(&'known self, on: &Id<{ Kind::Cluster }>, state: &'known Snapshot) -> Result<&'known Cluster, DeploymentError> {
        let recorded = state.declared.iter().flat_map(|environment| &environment.clusters);
        iter::chain(&self.environment.clusters, recorded).find(|cluster| cluster.id == *on).ok_or_else(|| refused(&on.into(), "is not declared"))
    }

    async fn cluster(&self, cluster: &Cluster) -> Result<zirbana_kubernetes::Cluster, DeploymentError> {
        let address = Address::from(&cluster.id);
        let connecting = async || match &cluster.distribution {
            Distribution::Kubernetes(Kubernetes { context, .. }) => {
                let kubeconfig = self.accounts.credentials().await?.require(&cluster_variable(&cluster.id)).map_err(|missing| DeploymentError::from(missing).at(address.clone()))?;
                Ok(zirbana_kubernetes::Cluster::connect(zirbana_kubernetes::kubeconfig(kubeconfig, context.as_ref().map(AsRef::as_ref)).await?)?)
            }
            Distribution::K3s(K3s { servers, .. }) => {
                let servers = self.reach(servers, &self.state().await?).await;
                Ok(zirbana_k3s::connect(NEVec::try_from_vec(servers.into_values().collect()).ok_or_else(|| refused(&address, "has no server that answers"))?).await?)
            }
        };
        self.shared.clusters.get(&address.to_string(), connecting).await
    }
}

impl Claimed<'_> {
    pub(crate) async fn namespace(&self, on: &Id<{ Kind::Cluster }>) -> Result<Namespace, DeploymentError> { self.namespace_behind(Some(self.claim), on, &self.state()).await }
}

// --- [PROGRAMS]

impl Operator<'_> {
    pub(crate) async fn programs_in(&self, cluster: &Id<{ Kind::Cluster }>, state: &Snapshot) -> Result<Programs, DeploymentError> {
        let namespace = self.namespace(cluster, state).await?;
        let (versions, tasks) = tokio::join!(namespace.versions(), namespace.tasks());
        let (versions, tasks) = both(versions.map_err(DeploymentError::from), tasks.map_err(DeploymentError::from))?;
        let declared = self.list::<App>().iter().flat_map(App::processes).map(AppProcess::reference);
        let recorded = state.records.keys().chain(state.replicas.keys()).filter_map(|address| ProcessReference::try_from(address).ok());
        let processes = declared.chain(recorded).map(|process| (service_name(&process), Address::from(&process))).collect::<BTreeMap<_, _>>();
        let is_here = |run: &TaskRun| run.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref) == Some(cluster);
        let latest = state.records.iter().filter_map(|(process, record)| Some((TaskRun::latest(record).filter(is_here)?.id, process))).collect::<BTreeMap<_, _>>();
        let tasks = tasks.into_iter().map(|(task, progress)| {
            let attempt = task.attempt;
            let present = latest.get(&attempt.to_string()).copied();
            let process = present.or_else(|| processes.iter().rfind(|(program, _)| attempt.name.starts_with(program.as_str())).map(|(_, process)| process)).cloned();
            ProgramTask { process, attempt, progress, is_latest: present.is_some() }
        });
        let versions = versions.into_iter().map(|rollout| (processes.get(&rollout.version.program).cloned(), rollout));
        Ok(Programs { namespace, versions: versions.collect(), tasks: tasks.collect() })
    }

    pub(crate) async fn observe_cluster(&self, cluster: &Cluster, state: &Snapshot) -> Result<(ResourceObservation, Option<Contents>), DeploymentError> {
        let is_ours = cluster.k3s().is_some();
        if is_ours && state.outputs::<work::clusters::Cluster>(&(&cluster.id).into()).is_none() {
            return Ok((ObservedState::Absent.into(), None));
        }
        let silent = |failure: DeploymentError| {
            tracing::warn!(cluster = %cluster.id, error = %failure, "does not answer, so `apply` looks after its members first");
            Ok((ObservedState::Differs(nebts! { "server".to_owned() }).into(), None))
        };
        let namespace = match self.namespace(&cluster.id, state).await {
            Err(failure) if is_ours => return silent(failure),
            connected => connected?,
        };
        match self.read_namespace(cluster, &namespace, state).await {
            Err(failure) if is_ours && matches!(failure.class(), FailureClass::Unavailable | FailureClass::Retry) => silent(failure),
            read => read.map(|(observation, contents)| (observation, Some(contents))),
        }
    }

    async fn read_namespace(&self, cluster: &Cluster, namespace: &Namespace, state: &Snapshot) -> Result<(ResourceObservation, Contents), DeploymentError> {
        let address = Address::from(&cluster.id);
        let recorded = state.outputs::<work::clusters::Cluster>(&address);
        let (server, status) = (namespace.cluster.server().to_string(), namespace.observe().await?);
        let found = status.as_ref().map(|status| status.uid.as_str());
        let is_elsewhere = |held: &&ClusterDetails| (held.server.as_str(), held.namespace.as_str()) != (server.as_str(), namespace.name.as_str()) && found != Some(held.uid.as_str());
        if let Some((ClusterDetails { server, namespace, .. }, held)) = recorded.filter(is_elsewhere).zip(state.placed_in(&cluster.id).into_iter().next()) {
            return Err(refused(
                &address,
                format!("still has {held} in namespace `{namespace}` at {server}, which this declaration no longer names. State the former one again and remove what it holds first"),
            ));
        }
        admitted(&address, cluster, namespace, status.as_ref()).await?;
        self.propose_routes(cluster, state).await?;
        let contents = contents(namespace, &cluster.id, state).await?;
        let field = Field::compared("namespace", [Reading::Unknown, Reading::known(recorded.map(|held| &held.uid)), Reading::present(found)]);
        let state = match (found, recorded) {
            (None, _) => ObservedState::Absent,
            (Some(uid), Some(held)) if held.uid != uid => ObservedState::Differs(nebts! { "namespace".to_owned() }),
            (Some(_), Some(held)) if held.server != server => ObservedState::Differs(nebts! { "server".to_owned() }),
            (Some(_), _) => ObservedState::Current,
        };
        Ok((ResourceObservation::from(state).with_fields(field), contents))
    }
}

async fn contents(namespace: &Namespace, cluster: &Id<{ Kind::Cluster }>, state: &Snapshot) -> Result<Contents, DeploymentError> {
    let held = state.volumes.iter().filter_map(|volume| Some((volume, volume.stored.claim().filter(|(on, _)| *on == cluster)?.1)));
    let claims = held.map(async |(volume, uid)| {
        let (name, claim) = (volume.name(), namespace.claim(volume.name()).await?);
        let finding = claim.as_ref().map_or("is gone, and its data with it", |_| "is not the one that held its data, as somebody made another one under that name");
        Ok(claim.is_none_or(|claim| claim.uid != uid).then(|| (volume.owner(), format!("claim {name} in {cluster} {finding}"))))
    });
    let (programs, lost) = tokio::join!(namespace.versions(), DeploymentError::settled::<_, Vec<_>>(claims));
    let (programs, lost) = both(programs.map_err(DeploymentError::from), lost)?;
    Ok(Contents { programs, lost: lost.into_iter().flatten().collect() })
}

async fn admitted(address: &Address, cluster: &Cluster, namespace: &Namespace, status: Option<&NamespaceStatus>) -> Result<(), DeploymentError> {
    let name = &namespace.name;
    match (&cluster.namespace, status) {
        (Some(_), None) => Err(refused(address, format!("has no namespace `{name}`. Create it there, or leave out `namespace` for one of this environment alone"))),
        (Some(_), Some(NamespaceStatus { is_ending: true, .. })) => Err(DeploymentError::reported(FailureClass::Unavailable, format!("the cluster is removing namespace `{name}`"))),
        (Some(_), Some(_)) => Ok(()),
        (None, Some(NamespaceStatus { owner, .. })) if owner.as_ref() != Some(&namespace.owner) => {
            let owner = owner.as_ref().map_or_else(|| "somebody else".to_owned(), |owner| format!("{} of {}", owner.project, owner.manager));
            Err(refused(address, format!("has a namespace `{name}` that belongs to {owner}. State it as `namespace` to use it, or rename this environment")))
        }
        (None, _) => {
            let missing = namespace.propose().await?.into_iter().filter(Finding::prevents_start).join("\n");
            missing.is_empty().ok_or_else(|| refused(address, format!("takes no namespace `{name}` from this login:\n{missing}")))
        }
    }
}

// --- [APPLICATION]

impl Claimed<'_> {
    pub(crate) async fn converge_cluster(&self, connectivity: Option<&Connectivity<'_>>, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = step.change.address.clone();
        let cluster = self.find::<Cluster>(&address).ok_or_else(|| refused(&address, "has no recorded declaration"))?;
        match (&cluster.distribution, connectivity) {
            (Distribution::Kubernetes(_), _) => Ok(Outputs::confidential::<work::clusters::Cluster>(self.provide_namespace(cluster, step).await?, ClusterIdentity::default())),
            (Distribution::K3s(k3s), Some(connectivity)) => boxed(|| self.converge_k3s(connectivity, cluster, k3s, step)).await,
            (Distribution::K3s(_), None) => Err(refused(&address, "is installed by `apply` alone")),
        }
    }

    pub(crate) async fn remove_cluster(&self, step: &Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let id = Id::<{ Kind::Cluster }>::try_from(&step.change.address).map_err(|error| refused(&step.change.address, error.to_string()))?;
        let state = self.state();
        match self.declared_cluster(&id, &state) {
            Ok(Cluster { distribution: Distribution::K3s(_), .. }) => boxed(|| self.remove_k3s(&id, step)).await?,
            Ok(Cluster { namespace: Some(_), .. }) => (),
            Ok(_) | Err(_) => {
                let (deadline, recorded) = (Instant::now() + step.remaining()?, state.outputs::<work::clusters::Cluster>(&step.change.address));
                let ending = async {
                    let namespace = self.namespace(&id).await?;
                    let is_own = |status: &NamespaceStatus| status.owner.as_ref() == Some(&namespace.owner) && recorded.is_none_or(|recorded| recorded.uid == status.uid);
                    if namespace.observe().await?.as_ref().is_some_and(is_own) { Ok(namespace.terminate(deadline).await?) } else { Ok::<_, DeploymentError>(()) }
                };
                step.bounded(ending).await??;
            }
        }
        Ok(Outputs::default())
    }

    async fn provide_namespace(&self, cluster: &Cluster, step: &Step<'_, Infrastructure>) -> Result<ClusterDetails, DeploymentError> {
        let deadline = Instant::now() + step.remaining()?;
        let providing = async {
            let namespace = self.namespace(&cluster.id).await?;
            let absent = || refused(&(&cluster.id).into(), format!("has no namespace `{}`. Create it there, or leave out `namespace`", namespace.name));
            let NamespaceStatus { uid, .. } = match cluster.namespace {
                None => namespace.create(deadline).await?,
                Some(_) => namespace.observe().await?.ok_or_else(absent)?,
            };
            Ok(ClusterDetails { server: namespace.cluster.server().to_string(), namespace: namespace.name, uid, .. })
        };
        step.bounded(providing).await?
    }
}

// --- [CONTENTS]

impl Snapshot {
    pub(crate) fn placed_in(&self, cluster: &Id<{ Kind::Cluster }>) -> BTreeSet<Address> {
        let target = ComputeTarget::from(cluster.clone());
        let copies = self.replicas.iter().filter(|(_, replicas)| replicas.present().any(|member| member.on == target)).map(|(process, _)| process.clone());
        let tasks = self.records.iter().filter(|(_, record)| TaskRun::latest(record).is_some_and(|run| run.exit.is_none() && run.target.as_ref() == Some(&target))).map(|(task, _)| task.clone());
        let volumes = self.volumes.iter().filter(|volume| volume.on.contains(&target)).map(VolumeEntry::owner);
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
        self.volumes.retain(|volume| !volumes.contains(&volume.owner()));
        for replicas in self.replicas.values_mut() {
            replicas.members.retain(|_, member| member.on != target);
            replicas.places.remove(&target);
        }
        let publications =
            mem::take(&mut self.publications).into_iter().map(|(address, publication)| (address, Publication { clusters: publication.clusters.filter(|known| known != cluster), ..publication }));
        self.publications = publications.filter(|(_, publication)| !publication.is_empty()).collect();
    }
}

// --- [NAMES]

pub(crate) fn claim_name(volumes: &Volumes, volume: &Id<{ Kind::Volume }>) -> String {
    let claim = |held: &StoredVolume| matches!(held.place, Place::Claim { .. }).then(|| held.volume.clone());
    volumes.declared(volume).and_then(claim).unwrap_or_else(|| {
        let taken = volumes.stored.values().filter_map(claim).collect::<BTreeSet<_>>();
        let name = numbered_label(volume.name().to_string());
        let numbered = (1..).map(|number: usize| format!("{name}-{number}"));
        iter::once(name.clone()).chain(numbered).find(|name| !taken.contains(name)).unwrap_or_else(|| name.clone())
    })
}
