pub mod apply;
pub mod plan;
pub mod removal;
pub mod replacement;

use core::fmt;
use core::hash::BuildHasher;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerSummary, ImageInspect, Network, NetworkCreateRequest, Volume};
use bollard::query_parameters::{InspectImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions};
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;

use crate::client::Docker;
use crate::containers::summary_id;
use crate::errors::{DockerError, found};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Namespace(Cow<'static, str>);

impl Namespace {
    #[must_use]
    pub const fn new(name: &'static str) -> Self { Self(Cow::Borrowed(name)) }

    #[must_use]
    pub fn key(&self, label: impl Into<&'static str>) -> String { format!("{self}.{}", label.into()) }

    pub fn value<'held, S>(&self, labels: Option<&'held HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&'held str>
    where S: BuildHasher {
        labels?.get(&self.key(label)).map(String::as_str)
    }

    pub(crate) fn admits(&self, requested: Option<&HashMap<String, String>>, held: Option<&HashMap<String, String>>) -> bool {
        let owners = [Label::Home, Label::Session, Label::Engine];
        let shared = owners.into_iter().all(|label| self.value(held, label).is_none());
        let is_owner = |key: &String| owners.into_iter().any(|label| *key == self.key(label));
        requested.into_iter().flatten().all(|(key, value)| held.and_then(|held| held.get(key)) == Some(value) || shared && is_owner(key))
            && owners.into_iter().chain([Label::Project]).all(|label| self.value(held, label).is_none() || self.value(requested, label).is_some())
    }
}

impl From<String> for Namespace {
    fn from(name: String) -> Self { Self(Cow::Owned(name)) }
}

impl fmt::Display for Namespace {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str(&self.0) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum Label {
    Project,
    Name,
    ConfigHash,
    Image,
    Readiness,
    Uploads,
    Manager,
    Replacement,
    Time,
    Renew,
    Expiry,
    Deadline,
    Home,
    Session,
    Engine,
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Owner {
    pub home: String,
    pub session: String,
    pub engine: String,
}

impl Owner {
    #[must_use]
    pub fn labels(&self, namespace: &Namespace) -> HashMap<String, String> {
        let Self { home, session, engine } = self;
        HashMap::from([(Label::Home, home), (Label::Session, session), (Label::Engine, engine)].map(|(label, value)| (namespace.key(label), value.clone())))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub namespace: Namespace,
    pub name: String,
    pub owner: Option<Owner>,
    pub folder: Option<String>,
}

impl fmt::Display for Project {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str(&self.name) }
}

impl Project {
    #[must_use]
    pub fn new(namespace: Namespace, name: impl Into<String>) -> Self { Self { namespace, name: name.into(), owner: None, folder: None } }

    #[must_use]
    pub fn owned_by(self, owner: Owner) -> Self { Self { owner: Some(owner), ..self } }

    #[must_use]
    pub fn helper(namespace: Namespace) -> Self { Self::new(namespace, "helper") }

    #[must_use]
    pub fn container_name(&self, name: impl fmt::Display) -> String { format!("{}.{self}.{name}", self.namespace) }

    #[must_use]
    pub fn labels(&self) -> HashMap<String, String> {
        let mut labels = self.owner.as_ref().map_or_default(|owner| owner.labels(&self.namespace));
        let folder = self.folder.iter().map(|folder| (Label::Folder, folder));
        labels.extend(folder.chain([(Label::Project, &self.name)]).map(|(label, value)| (self.namespace.key(label), value.clone())));
        labels
    }

    #[must_use]
    pub fn network(&self) -> NetworkCreateRequest {
        NetworkCreateRequest { name: format!("{}.{self}", self.namespace), driver: Some("bridge".to_owned()), labels: Some(self.labels()), ..NetworkCreateRequest::default() }
    }

    pub fn label<'held, S>(&self, labels: Option<&'held HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&'held str>
    where S: BuildHasher {
        self.namespace.value(labels, label)
    }

    #[must_use]
    pub fn owns<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.label(labels, Label::Project) == Some(&self.name)
    }

    pub(crate) fn shares(&self, labels: Option<&HashMap<String, String>>) -> bool { self.namespace.admits(Some(&self.labels()), labels) }

    pub(crate) fn matches<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.owns(labels) && self.scope().into_iter().all(|(label, expected)| self.label(labels, label) == expected)
    }

    pub(crate) fn scope(&self) -> [(Label, Option<&str>); 3] {
        let owner = self.owner.as_ref();
        [(Label::Home, owner.map(|owner| owner.home.as_str())), (Label::Session, owner.map(|owner| owner.session.as_str())), (Label::Engine, owner.map(|owner| owner.engine.as_str()))]
    }

    pub(crate) fn filter(&self) -> HashMap<String, Vec<String>> { filters("label", vec![format!("{}={self}", self.namespace.key(Label::Project))]) }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub containers: Vec<ContainerInspectResponse>,
    pub images: BTreeMap<String, ImageInspect>,
    pub networks: Vec<Network>,
    pub network_members: BTreeMap<String, BTreeSet<String>>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
    pub pending_restart: BTreeSet<String>,
    pub home: Option<String>,
    pub retained_containers: BTreeSet<String>,
    pub retain_others: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn project_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> {
        let options = ListContainersOptions { all: true, filters: Some(project.filter()), ..ListContainersOptions::default() };
        let mut containers = self.api().list_containers(Some(options)).await?;
        containers.retain(|held| project.owns(held.labels.as_ref()));
        Ok(containers)
    }

    pub async fn observe_project(&self, project: &Project, bound: NonZero<usize>) -> Result<Observation, NEVec<DockerError>> {
        let prefix = regex_syntax::escape(&project.container_name(""));
        let inspections = async {
            let owned = self.project_containers(project).await?;
            let ids = owned.iter().map(|held| summary_id(held).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
            let inspected = stream::iter(ids).map(async |id| self.container(&id).await).buffer_unordered(bound.get()).filter_map(async |answer| answer.transpose()).collect::<Vec<_>>().await;
            let containers = inspected.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
            let images = containers.iter().filter_map(|held| held.image.clone()).collect::<BTreeSet<_>>();
            let images = stream::iter(images)
                .map(async |id| {
                    let options = InspectImageOptions { manifests: true, ..InspectImageOptions::default() };
                    Ok(found(self.api().inspect_image(&id, Some(options)).await)?.map(|image| (id, image)))
                })
                .buffer_unordered(bound.get())
                .filter_map(async |answer| answer.transpose())
                .collect::<Vec<_>>()
                .await;
            Ok::<_, NEVec<DockerError>>((containers, images.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?))
        };
        let options = ListContainersOptions { all: true, filters: Some(filters("name", vec![format!("^/{prefix}")])), ..ListContainersOptions::default() };
        let listed = async { self.api().list_containers(Some(options)).await.map_err(DockerError::from) };
        let volumes = async {
            let (by_name, by_label) = future::join(self.volumes(filters("name", vec![format!("^{prefix}")])), self.volumes(project.filter())).await;
            Validated::from(by_name).map2(Validated::from(by_label), |named, owned| named.into_iter().chain(owned).unique_by(|volume| volume.name.clone()).collect())
        };
        let networks = async {
            match self.api().list_networks(None::<ListNetworksOptions>).await {
                Ok(networks) => self.network_members(&networks, project, bound).await.map(|members| {
                    let visible = networks.into_iter().filter(|network| !project.owns(network.labels.as_ref()) || network.id.as_ref().is_some_and(|id| members.contains_key(id)));
                    (visible.collect(), members)
                }),
                Err(error) => Validated::fail(DockerError::from(error)),
            }
        };
        let (inspections, listed, networks, volumes) = future::join4(inspections, listed, networks, volumes).await;
        inspections
            .map_or_else(Validated::Fail, Validated::Good)
            .map4(Validated::from(listed), networks, volumes, |(containers, images), listed, (networks, network_members), volumes| Observation {
                containers,
                images,
                networks,
                network_members,
                listed,
                volumes,
                ..Observation::default()
            })
            .ok()
    }

    pub(crate) async fn volumes(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<Volume>, DockerError> {
        let listed = self.api().list_volumes(Some(ListVolumesOptions { filters: Some(filters) })).await?;
        warn("volumes", listed.warnings.into_iter().flatten());
        Ok(listed.volumes.unwrap_or_default())
    }
}

pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub fn warn(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}
