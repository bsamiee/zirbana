pub mod plan;
pub mod removal;
pub mod replacement;

use core::fmt;
use core::hash::BuildHasher;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerSummary, Network, NetworkCreateRequest, Volume};
use bollard::query_parameters::{ListNetworksOptions, ListVolumesOptions};
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;

use crate::client::Docker;
use crate::containers::summary_id;
use crate::errors::DockerError;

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
        let shared = Owner::LABELS.into_iter().all(|label| self.value(held, label).is_none());
        let is_owner = |key: &String| Owner::LABELS.into_iter().any(|label| *key == self.key(label));
        requested.into_iter().flatten().all(|(key, value)| held.and_then(|held| held.get(key)) == Some(value) || shared && is_owner(key))
            && Owner::LABELS.into_iter().chain([Label::Project]).all(|label| self.value(held, label).is_none() || self.value(requested, label).is_some())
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
    ImageId,
    Inherited,
    Readiness,
    Uploads,
    Manager,
    Replacement,
    Time,
    Renew,
    Expiry,
    Deadline,
    Drain,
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
    const LABELS: [Label; 3] = [Label::Home, Label::Session, Label::Engine];

    #[must_use]
    pub fn labels(&self, namespace: &Namespace) -> HashMap<String, String> {
        let Self { home, session, engine } = self;
        Self::LABELS.into_iter().zip([home, session, engine]).map(|(label, value)| (namespace.key(label), value.clone())).collect()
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
        let options = [("enable_icc", "true"), ("gateway_mode_ipv4", "nat"), ("gateway_mode_ipv6", "nat")].map(|(option, value)| (format!("com.docker.network.bridge.{option}"), value.to_owned()));
        NetworkCreateRequest {
            name: format!("{}.{self}", self.namespace),
            driver: Some("bridge".to_owned()),
            options: Some(options.into()),
            labels: Some(self.labels()),
            ..NetworkCreateRequest::default()
        }
    }

    pub(crate) fn label<'held, S>(&self, labels: Option<&'held HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&'held str>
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
        let own = self.labels();
        self.owns(labels) && Owner::LABELS.into_iter().all(|label| self.label(labels, label) == self.label(Some(&own), label))
    }

    pub(crate) fn filter(&self) -> HashMap<String, Vec<String>> { filters("label", vec![format!("{}={self}", self.namespace.key(Label::Project))]) }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub containers: Vec<ContainerInspectResponse>,
    pub networks: Vec<Network>,
    pub network_members: BTreeMap<String, BTreeSet<String>>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
    pub volumes_complete: bool,
    pub pending_restart: BTreeSet<String>,
    pub home: Option<String>,
    pub serving: BTreeSet<String>,
    pub retain_others: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn project_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> {
        let mut containers = self.containers(project.filter()).await?;
        containers.retain(|held| project.owns(held.labels.as_ref()));
        Ok(containers)
    }

    pub async fn observe_project(&self, project: &Project, bound: NonZero<usize>) -> Result<Observation, NEVec<DockerError>> {
        let prefix = regex_syntax::escape(&project.container_name(""));
        let inspections = async {
            let owned = self.project_containers(project).await?;
            let ids = owned.iter().map(|held| summary_id(held).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
            each(ids.iter().map(|id| self.container(id)).collect(), bound).await.map(|held| held.into_iter().flatten().collect::<Vec<_>>())
        };
        let listed = self.containers(filters("name", vec![format!("^/{prefix}")]));
        let volumes = async {
            let (by_name, by_label) = future::join(self.volume_inventory(filters("name", vec![format!("^{prefix}")])), self.volume_inventory(project.filter())).await;
            Validated::from(by_name).map2(Validated::from(by_label), |(named, names_complete), (owned, labels_complete)| {
                (named.into_iter().chain(owned).unique_by(|volume| volume.name.clone()).collect(), names_complete && labels_complete)
            })
        };
        let networks = async {
            let networks = self.api().list_networks(None::<ListNetworksOptions>).await.map_err(DockerError::from)?;
            let members = self.network_members(&networks, project, bound).await?;
            let visible = networks.into_iter().filter(|network| !project.owns(network.labels.as_ref()) || network.id.as_ref().is_some_and(|id| members.contains_key(id)));
            Ok::<_, NEVec<DockerError>>((visible.collect(), members))
        };
        let (inspections, listed, networks, volumes) = future::join4(inspections, listed, networks, volumes).await;
        inspections
            .map_or_else(Validated::Fail, Validated::Good)
            .map4(Validated::from(listed), networks.map_or_else(Validated::Fail, Validated::Good), volumes, |containers, listed, (networks, network_members), (volumes, volumes_complete)| {
                Observation { containers, networks, network_members, listed, volumes, volumes_complete, ..Observation::default() }
            })
            .ok()
    }

    pub(crate) async fn volumes(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<Volume>, DockerError> { Ok(self.volume_inventory(filters).await?.0) }

    async fn volume_inventory(&self, filters: HashMap<String, Vec<String>>) -> Result<(Vec<Volume>, bool), DockerError> {
        let listed = self.api().list_volumes(Some(ListVolumesOptions { filters: Some(filters) })).await?;
        let warnings = listed.warnings.unwrap_or_default();
        let complete = listed.volumes.is_some() && warnings.iter().all(String::is_empty);
        warn("volumes", warnings);
        Ok((listed.volumes.unwrap_or_default(), complete))
    }
}

pub(crate) async fn each<T>(attempts: Vec<impl Future<Output = Result<T, DockerError>>>, bound: NonZero<usize>) -> Result<Vec<T>, NEVec<DockerError>> {
    stream::iter(attempts).buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
}

pub(crate) async fn ensured<T>(observe: impl AsyncFn() -> Result<Option<T>, DockerError>, create: impl AsyncFnOnce() -> Result<T, DockerError>) -> Result<T, DockerError> {
    if let Some(held) = observe().await? {
        return Ok(held);
    }
    match create().await {
        Err(source) => observe().await.ok().flatten().ok_or(source),
        created => created,
    }
}

pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub fn warn(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}
