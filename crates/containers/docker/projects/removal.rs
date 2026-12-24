use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerSummary, Network, Volume};
use bollard::query_parameters::{ListNetworksOptions, RemoveVolumeOptions};
use futures::future;
use nonempty_collections::NEVec;
use validated::Validated;

use crate::client::Docker;
use crate::containers::{labels, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, all, found};
use crate::projects::{Label, Namespace, Project, each, filters};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'scope> {
    pub namespace: &'scope Namespace,
    pub home: &'scope str,
    pub engine: &'scope str,
    pub session: Option<&'scope str>,
    pub project: Option<&'scope str>,
}

impl Scope<'_> {
    fn stated(&self) -> impl Iterator<Item = (Label, &str)> {
        [(Label::Home, Some(self.home)), (Label::Engine, Some(self.engine)), (Label::Session, self.session), (Label::Project, self.project)]
            .into_iter()
            .filter_map(|(label, value)| Some((label, value?)))
    }

    fn filter(&self) -> HashMap<String, Vec<String>> { filters("label", self.stated().map(|(label, value)| format!("{}={value}", self.namespace.key(label))).collect()) }

    fn holds(&self, labels: Option<&HashMap<String, String>>) -> bool {
        self.namespace.value(labels, Label::Session).is_some() && self.stated().all(|(label, value)| self.namespace.value(labels, label) == Some(value))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    async fn resources(&self, filters: HashMap<String, Vec<String>>) -> Validated<(Vec<ContainerSummary>, Vec<Network>, Vec<Volume>), DockerError> {
        let networks = async { self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters.clone()) })).await.map_err(DockerError::from) };
        let (containers, networks, volumes) = future::join3(self.containers(filters.clone()), networks, self.volumes(filters.clone())).await;
        Validated::from(containers).map3(Validated::from(networks), Validated::from(volumes), |containers, networks, volumes| (containers, networks, volumes))
    }

    pub async fn engines(&self, namespace: &Namespace, home: &str) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let labelled = filters("label", vec![format!("{}={home}", namespace.key(Label::Home))]);
        self.resources(labelled)
            .await
            .map(|(containers, networks, volumes)| {
                let labels = containers.into_iter().map(|held| held.labels).chain(networks.into_iter().map(|held| held.labels)).chain(volumes.into_iter().map(|held| Some(held.labels)));
                labels.filter_map(|labels| namespace.value(labels.as_ref(), Label::Engine).map(str::to_owned)).collect()
            })
            .ok()
    }

    pub async fn remove_owned(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let durable = |held: Option<&String>, labels| held.is_some_and(|held| held == id) && project.owns(labels) && project.label(labels, Label::Session).is_none();
        let (container, network) = future::join(self.container(id), self.network(id)).await;
        let owner = match (container?, network?) {
            (None, None) => return Ok(()),
            (Some(held), _) if durable(held.id.as_ref(), labels(&held)) => return self.stop_and_remove(id).await,
            (None, Some(held)) if durable(held.id.as_ref(), held.labels.as_ref()) => return self.remove_network(held.name.as_deref().unwrap_or(id), id).await,
            (Some(held), _) => ConflictOwner::Container(held.id),
            (None, Some(held)) => ConflictOwner::Network(held.id),
        };
        Err(Conflict { name: id.to_owned(), owner }.into())
    }

    pub async fn remove_scope(&self, scope: Scope<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let (containers, networks, volumes) = self.resources(scope.filter()).await.ok()?;
        let owned = containers.into_iter().filter(|held| scope.holds(held.labels.as_ref()));
        let groups: (Vec<_>, Vec<_>) = owned.partition(|held| scope.namespace.value(held.labels.as_ref(), Label::Manager).is_some());
        for group in <[_; 2]>::from(groups) {
            let ids = group.iter().map(|held| summary_id(held).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
            each(ids.iter().map(|id| self.stop_and_remove(id)).collect(), bound).await?;
        }
        let networks = networks.into_iter().filter(|held| scope.holds(held.labels.as_ref())).filter_map(|held| held.id).collect::<Vec<_>>();
        let volumes = volumes.into_iter().filter(|held| scope.holds(Some(&held.labels))).map(|held| held.name);
        let remove_volume = async |name: String| match self.volume(&name).await? {
            Some(held) if scope.holds(Some(&held.labels)) => found(self.api().remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop),
            Some(_) | None => Ok(()),
        };
        let (networks, volumes) = future::join(each(networks.iter().map(|id| self.remove_network(id, id)).collect(), bound), each(volumes.map(remove_volume).collect(), bound)).await;
        all(networks.err().into_iter().chain(volumes.err()).flatten().collect())
    }
}
