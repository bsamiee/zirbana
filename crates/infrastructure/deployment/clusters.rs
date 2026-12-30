use core::iter;
use std::collections::BTreeSet;
use std::collections::btree_map::Entry;
use std::io::ErrorKind;

use futures::future::OptionFuture;
use itertools::Itertools;
use oci_spec::image::{Os, Platform};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::cluster::{Cluster, Distribution, Kubernetes};
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::Project;
use zirbana_kubernetes::versions::Version;
use zirbana_kubernetes::{Access, Namespace, Owner};
use zirbana_registry::platforms;

use crate::DeploymentError;
use crate::accounts::credentials::cluster_variable;
use crate::errors::refused;
use crate::host::Run;
use crate::host::ownership::NAMESPACE;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::state::availability::Vacancy;
use crate::state::volumes::{NamedStorage, NamedVolume, Volumes};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod k3s;
pub(crate) mod namespaces;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connections<'_> {
    pub(crate) async fn namespace(&self, cluster: &Cluster, claim: Option<&Claim>) -> Result<Namespace, DeploymentError> {
        let connected = self.cluster(cluster).await?;
        let connected = match claim {
            Some(claim) => claim.fenced_cluster(connected),
            None => connected,
        };
        Ok(connected.namespace(namespace_name(self.project, cluster), Owner::new(NAMESPACE.to_string(), label(self.project.name.clone(), LABEL))?))
    }

    pub(crate) async fn namespace_on(&self, on: &Id<{ Kind::Cluster }>, state: &Snapshot, claim: Option<&Claim>) -> Result<Namespace, DeploymentError> {
        self.namespace(self.declared_cluster(on, state)?, claim).await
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
        let mut connected = self.operator.clusters.lock().await;
        match connected.entry(cluster.id.clone()) {
            Entry::Occupied(connected) => Ok(connected.get().clone()),
            Entry::Vacant(vacant) => Ok(vacant.insert(self.connect_cluster(cluster).await?).clone()),
        }
    }

    async fn connect_cluster(&self, cluster: &Cluster) -> Result<zirbana_kubernetes::Cluster, DeploymentError> {
        match &cluster.distribution {
            Distribution::Kubernetes(Kubernetes { context, .. }) => {
                let name = cluster_variable(&cluster.id);
                let names = &self.operator.supplier_accounts().await?.credentials.names;
                let kubeconfig = names.get(name.as_ref()).ok_or_else(|| refused(&Address::from(&cluster.id), format!("needs its kubeconfig in `{name}`, which is not set")))?;
                Ok(zirbana_kubernetes::Cluster::connect(Access::kubeconfig(kubeconfig, context.as_ref().map(AsRef::as_ref)).await?)?)
            }
            Distribution::K3s(k3s) => k3s::connect(self, cluster, k3s).await,
        }
    }
}

// --- [MEMBERS]

pub(crate) async fn vacate(_: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    OptionFuture::from(joined(operator, machine).map(|cluster| Box::pin(k3s::vacate(operator, claim, cluster, machine)))).await.unwrap_or(Ok(Vacancy::Ready))
}

pub(crate) async fn readmit(_: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    OptionFuture::from(joined(operator, machine).map(|cluster| Box::pin(k3s::readmit(operator, claim, cluster, machine)))).await.unwrap_or(Ok(Vacancy::Ready))
}

pub(crate) async fn give_up(operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    OptionFuture::from(joined(operator, machine).map(|cluster| Box::pin(k3s::give_up(operator, claim, cluster, machine)))).await.unwrap_or(Ok(Vacancy::Ready))
}

fn joined<'environment>(operator: &Operator<'environment>, machine: &Machine) -> Option<&'environment Cluster> {
    operator.environment?.clusters.iter().find(|cluster| cluster.members().any(|member| *member == machine.id))
}

// --- [NAMES]

const LABEL: usize = 63;
const DIGITS: usize = 10;

pub(crate) fn namespace_name(project: &Project, cluster: &Cluster) -> String { cluster.namespace.as_ref().map_or_else(|| label(project.name.replace('.', "--"), LABEL), ToString::to_string) }

pub(crate) fn service_name(ProcessReference { app, process }: &ProcessReference) -> String { label(format!("{}--{process}", app.name()), LABEL - DIGITS - 1) }

pub(crate) fn version(namespace: &Namespace, process: &ProcessReference, release: Uuid) -> Version { namespace.version(service_name(process), version_id(release)) }

pub(crate) fn version_id(release: Uuid) -> String {
    let mut release = release.simple().to_string();
    release.split_off(release.len() - DIGITS)
}

pub(crate) fn named_version(namespace: &Namespace, name: &str) -> Option<Version> { name.rsplit_once('-').map(|(program, id)| namespace.version(program, id)) }

pub(crate) fn claim_name(volumes: &Volumes, volume: &Id<{ Kind::Volume }>) -> String {
    let claim = |held: &NamedVolume| matches!(held.storage, NamedStorage::Cluster { .. }).then(|| held.volume.clone());
    volumes.named.get(volume).and_then(claim).unwrap_or_else(|| {
        let taken = volumes.named.values().filter_map(claim).collect::<BTreeSet<_>>();
        let name = label(volume.name().to_string(), LABEL - DIGITS - 1);
        let numbered = (1..).map(|number: usize| format!("{name}-{number}"));
        iter::once(name.clone()).chain(numbered).find(|name| !taken.contains(name)).unwrap_or_else(|| name.clone())
    })
}

fn label(name: String, longest: usize) -> String {
    if name.len() <= longest {
        return name;
    }
    let digest = hex::encode(Sha256::digest(name.as_bytes()));
    format!("{name:.*}-{digest:.DIGITS$}", longest - DIGITS - 1)
}
