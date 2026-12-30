use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerSummary, Network, Volume};
use bollard::query_parameters::ListNetworksOptions;
use futures::{TryFutureExt, future};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use serde::Serialize;

use crate::client::{Docker, run_bounded};
use crate::containers::{Container, files::Contents, names, summary_id};
use crate::errors::DockerError;
use crate::networks::members;
use crate::ownership::Project;

// --- [MODULES] -------------------------------------------------------------------------

pub mod plan;
pub mod removal;
pub mod replacement;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub project: Project,
    pub time: Timestamp = Timestamp::UNIX_EPOCH,
    pub containers: Vec<Container> = Vec::new(),
    pub contents: BTreeMap<String, Contents> = BTreeMap::new(),
    pub listed: Vec<ContainerSummary> = Vec::new(),
    pub networks: Vec<Network> = Vec::new(),
    pub network_members: BTreeMap<String, BTreeMap<String, ContainerSummary>> = BTreeMap::new(),
    pub volumes: Vec<Volume> = Vec::new(),
    pub volumes_complete: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Storage<'held> {
    pub kept: BTreeSet<&'held str>,
    pub removed: BTreeSet<&'held str>,
}

impl Observation {
    #[must_use]
    pub fn revision(&self, name: &str) -> Option<&Digest> {
        let container = self.containers.iter().find(|container| container.name == name)?;
        self.contents.get(&container.id)?.revision()
    }

    #[must_use]
    pub fn invocation(&self, id: &str) -> Option<&ContainerSummary> {
        let member = self.network_members.values().find_map(|members| members.get(id))?;
        names(member).any(|name| self.project.owns_invocation(member.labels.as_ref(), name)).then_some(member)
    }

    #[must_use]
    pub fn lacks_volume(&self, name: &str) -> bool { self.volumes_complete && self.volumes.iter().all(|held| held.name != name) }

    #[must_use]
    pub fn storage<'held>(&self, container: &'held Container) -> Storage<'held> {
        let (kept, removed) = container.volumes().partition(|name| self.volumes.iter().any(|volume| volume.name == *name));
        Storage { kept, removed }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn project_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> {
        self.containers(project.filter()).await.map(|mut listed| {
            listed.retain(|held| project.manages(held.labels.as_ref()));
            listed
        })
    }

    pub async fn observe_project(&self, project: &Project, bound: NonZero<usize>) -> Result<Observation, NEVec<DockerError>> {
        self.abandoned().await;
        let (time, prefix) = (Timestamp::now(), project.container_name(""));
        let inspecting = async {
            let listed = self.containers(HashMap::new()).await?;
            let owned = listed.iter().filter(|held| project.manages(held.labels.as_ref())).map(async |held| {
                let contents = self.contents(&project.namespace, held).await?;
                let container = self.container(summary_id(held)?).await?;
                Ok::<_, DockerError>(container.map(|container| ((container.id.clone(), contents), container)))
            });
            let (contents, containers): (BTreeMap<_, _>, Vec<_>) = run_bounded(owned.collect(), bound).await?.into_iter().flatten().unzip();
            Ok::<_, NEVec<DockerError>>((listed, containers, contents))
        };
        let networks = self.api().list_networks(None::<ListNetworksOptions>).map_err(|refused| NEVec::new(DockerError::from(refused)));
        let volumes = self.volume_inventory(HashMap::new()).map_err(NEVec::new);
        let (inspected, networks, volumes) = future::join3(inspecting, networks, volumes).await;
        let ((mut listed, containers, contents), networks, (mut volumes, volumes_complete)) = (inspected?, networks?, volumes?);

        listed.retain(|held| !project.manages(held.labels.as_ref()) || held.id.as_ref().is_some_and(|id| contents.contains_key(id)));
        let owned = networks.iter().filter(|held| project.owns(held.labels.as_ref())).filter_map(|held| held.id.as_deref().zip(held.name.as_deref()));
        let network_members = owned.map(|(id, name)| (id.to_owned(), members(&listed, id, name).map(|(member, held)| (member, held.clone())).collect())).collect();
        listed.retain(|held| names(held).any(|name| name.starts_with(&prefix)));
        volumes.retain(|held| held.name.starts_with(&prefix) || project.owns(Some(&held.labels)));
        Ok(Observation { project: project.clone(), time, containers, contents, listed, networks, network_members, volumes, volumes_complete })
    }
}
