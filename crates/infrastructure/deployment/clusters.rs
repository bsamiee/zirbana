use core::iter;
use std::collections::BTreeSet;
use std::collections::btree_map::Entry;
use std::io::ErrorKind;

use itertools::Itertools;
use oci_spec::image::{Os, Platform};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::cluster::{Cluster, Distribution, Kubernetes};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::Project;
use zirbana_kubernetes::versions::Version;
use zirbana_kubernetes::{Access, Namespace, Owner};
use zirbana_registry::platforms;

use crate::DeploymentError;
use crate::accounts::credentials::cluster_variable;
use crate::errors::refused;
use crate::host::ownership::NAMESPACE;
use crate::operator::{Claimed, Operator};
use crate::state::volumes::{Place, StoredVolume, Volumes};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod k3s;
pub(crate) mod namespaces;
pub(crate) mod reports;

// --- [VALUES] --------------------------------------------------------------------------

const DIGITS: usize = 10;
const LABEL: usize = 63;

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
        Ok(connected.namespace(namespace_name(&self.project, declared), Owner::new(NAMESPACE.to_string(), label(self.project.name.clone(), LABEL))?))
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
        let mut connected = self.shared.clusters.lock().await;
        match connected.entry(cluster.id.clone()) {
            Entry::Occupied(connected) => Ok(connected.get().clone()),
            Entry::Vacant(vacant) => Ok(vacant.insert(self.connect_cluster(cluster).await?).clone()),
        }
    }

    async fn connect_cluster(&self, cluster: &Cluster) -> Result<zirbana_kubernetes::Cluster, DeploymentError> {
        match &cluster.distribution {
            Distribution::Kubernetes(Kubernetes { context, .. }) => {
                let name = cluster_variable(&cluster.id);
                let names = &self.accounts.credentials().await?.names;
                let kubeconfig = names.get(name.as_ref()).ok_or_else(|| refused(&Address::from(&cluster.id), format!("needs its kubeconfig in `{name}`, which is not set")))?;
                Ok(zirbana_kubernetes::Cluster::connect(Access::kubeconfig(kubeconfig, context.as_ref().map(AsRef::as_ref)).await?)?)
            }
            Distribution::K3s(k3s) => self.connect_k3s(&cluster.id, k3s).await,
        }
    }
}

impl Claimed<'_> {
    pub(crate) async fn namespace(&self, on: &Id<{ Kind::Cluster }>) -> Result<Namespace, DeploymentError> { self.namespace_behind(Some(self.claim), on, &self.state()).await }
}

// --- [NAMES]

pub(crate) fn namespace_name(project: &Project, cluster: &Cluster) -> String { cluster.namespace.as_ref().map_or_else(|| label(project.name.replace('.', "--"), LABEL), ToString::to_string) }
pub(crate) fn service_name(ProcessReference { app, process }: &ProcessReference) -> String { label(format!("{}--{process}", app.name()), LABEL - DIGITS - 1) }
pub(crate) fn version(namespace: &Namespace, process: &ProcessReference, release: Uuid) -> Version { namespace.version(service_name(process), version_id(release)) }
pub(crate) fn named_version(namespace: &Namespace, name: &str) -> Option<Version> { name.rsplit_once('-').map(|(program, id)| namespace.version(program, id)) }

pub(crate) fn version_id(release: Uuid) -> String {
    let mut release = release.simple().to_string();
    release.split_off(release.len() - DIGITS)
}

pub(crate) fn claim_name(volumes: &Volumes, volume: &Id<{ Kind::Volume }>) -> String {
    let claim = |held: &StoredVolume| matches!(held.place, Place::Claim { .. }).then(|| held.volume.clone());
    volumes.declared(volume).and_then(claim).unwrap_or_else(|| {
        let taken = volumes.stored.values().filter_map(claim).collect::<BTreeSet<_>>();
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
