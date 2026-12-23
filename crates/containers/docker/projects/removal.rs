use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, RemoveVolumeOptions};
use futures::{FutureExt, StreamExt, future, stream};
use nonempty_collections::NEVec;
use validated::Validated;

use crate::client::Docker;
use crate::containers::summary_id;
use crate::errors::{DockerError, all, found};
use crate::projects::{Label, Namespace, filters};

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
    pub async fn engines(&self, namespace: &Namespace, home: &str) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let filter = || Some(filters("label", vec![format!("{}={home}", namespace.key(Label::Home))]));
        let containers = async { self.api().list_containers(Some(ListContainersOptions { all: true, filters: filter(), ..ListContainersOptions::default() })).await.map_err(DockerError::from) };
        let networks = async { self.api().list_networks(Some(ListNetworksOptions { filters: filter() })).await.map_err(DockerError::from) };
        let volumes = self.volumes(filter().unwrap_or_default());
        let (containers, networks, volumes) = future::join3(containers, networks, volumes).await;
        Validated::from(containers)
            .map3(Validated::from(networks), Validated::from(volumes), |containers, networks, volumes| {
                let labels = containers.into_iter().map(|held| held.labels).chain(networks.into_iter().map(|held| held.labels)).chain(volumes.into_iter().map(|held| Some(held.labels)));
                labels.filter_map(|labels| namespace.value(labels.as_ref(), Label::Engine).map(str::to_owned)).collect()
            })
            .ok()
    }

    pub async fn remove_scope(&self, scope: Scope<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let containers =
            async { self.api().list_containers(Some(ListContainersOptions { all: true, filters: Some(scope.filter()), ..ListContainersOptions::default() })).await.map_err(DockerError::from) };
        let networks = async { self.api().list_networks(Some(ListNetworksOptions { filters: Some(scope.filter()) })).await.map_err(DockerError::from) };
        let (containers, networks, volumes) = future::join3(containers, networks, self.volumes(scope.filter())).await;
        let (containers, networks, volumes) =
            Validated::from(containers).map3(Validated::from(networks), Validated::from(volumes), |containers, networks, volumes| (containers, networks, volumes)).ok()?;
        let owned = containers.into_iter().filter(|held| scope.holds(held.labels.as_ref()));
        let groups: (Vec<_>, Vec<_>) = owned.partition(|held| scope.namespace.value(held.labels.as_ref(), Label::Manager).is_some());
        for group in <[_; 2]>::from(groups) {
            let ids = group.iter().map(|held| summary_id(held).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
            each(ids, bound, |id| async move { self.stop_and_remove(&id).await }.boxed()).await?;
        }
        let networks = networks.into_iter().filter(|held| scope.holds(held.labels.as_ref())).filter_map(|held| held.id).collect();
        let volumes = volumes.into_iter().filter(|held| scope.holds(Some(&held.labels))).map(|held| held.name).collect();
        let (networks, volumes) = future::join(
            each(networks, bound, |id| async move { self.remove_network(&id, &id).await }.boxed()),
            each(volumes, bound, |name| {
                async move {
                    match self.volume(&name).await? {
                        Some(held) if scope.holds(Some(&held.labels)) => found(self.api().remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop),
                        Some(_) | None => Ok(()),
                    }
                }
                .boxed()
            }),
        )
        .await;
        all(networks.err().into_iter().chain(volumes.err()).flatten().collect())
    }
}

async fn each<F: Future<Output = Result<(), DockerError>>>(items: Vec<String>, bound: NonZero<usize>, remove: impl Fn(String) -> F) -> Result<(), NEVec<DockerError>> {
    let removals = stream::iter(items).map(remove).buffer_unordered(bound.get());
    all(removals.filter_map(|removed| core::future::ready(removed.err())).collect().await)
}
