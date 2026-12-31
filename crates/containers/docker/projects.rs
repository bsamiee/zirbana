use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerSummary, Network, Volume};
use bollard::query_parameters::ListNetworksOptions;
use futures::{TryFutureExt, future};
use jiff::Timestamp;
use oci_spec::image::Digest;
use serde::Serialize;

use crate::client::{ProjectClient, run_bounded};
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
    pub volumes: Vec<Volume> = Vec::new(),
    pub volumes_complete: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Storage<'held> {
    pub kept: BTreeSet<&'held str>,
    pub removed: BTreeSet<&'held str>,
}

impl Observation {
    pub fn container(&self, name: &str) -> Option<&Container> { self.containers.iter().find(|container| container.name == name) }

    pub fn running(&self, name: &str) -> Option<&Container> { self.container(name).filter(|container| container.is_running()) }

    pub fn revision(&self, name: &str) -> Option<&Digest> { self.contents.get(&self.container(name)?.id)?.revision() }

    pub fn volume(&self, name: &str) -> Option<&Volume> { self.volumes.iter().find(|volume| volume.name == name) }

    pub fn members<'held>(&'held self, network: &'held Network) -> impl Iterator<Item = (&'held str, &'held ContainerSummary)> {
        network.id.as_deref().zip(network.name.as_deref()).into_iter().flat_map(|(id, name)| members(&self.listed, id, name))
    }

    pub fn invocation(&self, id: &str) -> Option<&ContainerSummary> {
        let is_run = |held: &&ContainerSummary| names(held).any(|name| self.project.owns_invocation(held.labels.as_ref(), name));
        self.listed.iter().find(|held| held.id.as_deref() == Some(id)).filter(is_run)
    }

    pub fn lacks_volume(&self, name: &str) -> bool { self.volumes_complete && self.volumes.iter().all(|held| held.name != name) }

    pub fn storage<'held>(&self, container: &'held Container) -> Storage<'held> {
        let (kept, removed) = container.volumes().partition(|name| self.volumes.iter().any(|volume| volume.name == *name));
        Storage { kept, removed }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub async fn summaries(&self) -> Result<Vec<ContainerSummary>, DockerError> {
        self.containers(self.project.filter()).await.map(|mut listed| {
            listed.retain(|held| self.project.manages(held.labels.as_ref()));
            listed
        })
    }

    pub async fn observe(&self) -> Result<Observation, DockerError> {
        self.abandoned().await;
        let project = &self.project;
        let (time, prefix) = (Timestamp::now(), project.container_name(""));
        let inspecting = async {
            let mut listed = self.containers(HashMap::new()).await?;
            let owned = listed.iter().filter(|held| project.manages(held.labels.as_ref())).map(async |held| {
                let contents = self.contents(held).await?;
                let container = self.container(summary_id(held)?).await?;
                Ok::<_, DockerError>(container.map(|container| ((container.id.clone(), contents), container)))
            });
            let (contents, containers): (BTreeMap<_, _>, Vec<_>) = run_bounded(owned.collect(), self.concurrency).await?.into_iter().flatten().unzip();
            listed.retain(|held| !project.manages(held.labels.as_ref()) || held.id.as_ref().is_some_and(|id| contents.contains_key(id)));
            Ok::<_, DockerError>((listed, containers, contents))
        };
        let networks = self.api().list_networks(None::<ListNetworksOptions>).map_err(DockerError::from);
        let volumes = self.volume_inventory(HashMap::new());
        let (inspected, networks, volumes) = future::join3(inspecting, networks, volumes).await;
        let ((listed, containers, contents), networks, (mut volumes, volumes_complete)) = (inspected?, networks?, volumes?);
        volumes.retain(|held| held.name.starts_with(&prefix) || project.owns(Some(&held.labels)));
        Ok(Observation { project: project.clone(), time, containers, contents, listed, networks, volumes, volumes_complete })
    }
}
