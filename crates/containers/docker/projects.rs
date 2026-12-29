use core::{fmt, hash::BuildHasher, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerSummary, Network, NetworkCreateRequest, Volume};
use bollard::query_parameters::ListNetworksOptions;
use futures::{StreamExt, TryFutureExt, future, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use validated::Validated;

use crate::client::Docker;
use crate::containers::{files::Contents, mounted_volumes, name_of, names, summary_id};
use crate::errors::{ConflictOwner, DockerError};
use crate::networks::members;

// --- [MODULES] -------------------------------------------------------------------------

pub mod plan;
pub mod removal;
pub mod replacement;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, derive_more::From)]
#[from(String)]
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

    pub(crate) fn keyed<V: Into<String>>(&self, stated: impl IntoIterator<Item = (Label, V)>) -> impl Iterator<Item = (String, String)> {
        stated.into_iter().map(|(label, value)| (self.key(label), value.into()))
    }

    fn owner<'held, S>(&self, labels: Option<&'held HashMap<String, String, S>>) -> [Option<&'held str>; 3]
    where S: BuildHasher {
        Owner::LABELS.map(|label| self.value(labels, label))
    }

    fn durable_project<'held>(&self, labels: Option<&'held HashMap<String, String>>) -> Option<&'held str> {
        self.value(labels, Label::Project).filter(|_| self.owner(labels) == [None; 3] && self.value(labels, Label::Invocation).is_none())
    }

    pub(crate) fn conflict(&self, requested: Option<&HashMap<String, String>>, held: Option<&HashMap<String, String>>, foreign: ConflictOwner) -> Option<ConflictOwner> {
        let ([asking, holding], owner) = ([requested, held].map(|labels| self.owner(labels)), Owner::LABELS.map(|label| self.key(label)));
        let is_ours = self.value(held, Label::Project) == self.value(requested, Label::Project);
        let agrees = requested.into_iter().flatten().filter(|(key, _)| !owner.contains(key)).all(|(key, value)| held.and_then(|held| held.get(key)) == Some(value));
        match holding {
            [Some(home), Some(session), Some(engine)] if is_ours && holding != asking => {
                let [home, session, engine] = [home, session, engine].map(str::to_owned);
                Some(ConflictOwner::Session(Owner { home, session, engine }))
            }
            _ if is_ours && agrees && (holding == [None; 3] || holding == asking) => None,
            _ => Some(foreign),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum Label {
    Project,
    Name,
    ConfigHash,
    Inherited,
    Invocation,
    Readiness,
    Contents,
    Revision,
    Manager,
    Replacement,
    Time,
    Renew,
    Deadline,
    Drain,
    Home,
    Session,
    Engine,
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Owner {
    pub home: String,
    pub session: String,
    pub engine: String,
}

impl Owner {
    const LABELS: [Label; 3] = [Label::Home, Label::Session, Label::Engine];

    fn values(&self) -> [&str; 3] { [&self.home, &self.session, &self.engine] }

    #[must_use]
    pub fn labels(&self, namespace: &Namespace) -> HashMap<String, String> { namespace.keyed(Self::LABELS.into_iter().zip(self.values())).collect() }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{name}")]
pub struct Project {
    pub namespace: Namespace,
    pub name: String,
    pub owner: Option<Owner>,
    pub folder: Option<String>,
    pub journal: Option<Vec<String>>,
    pub network_peers: BTreeSet<String>,
    pub external_network: Option<String>,
}

impl Project {
    #[must_use]
    pub fn new(namespace: Namespace, name: impl Into<String>) -> Self {
        Self { namespace, name: name.into(), owner: None, folder: None, journal: None, network_peers: BTreeSet::new(), external_network: None }
    }

    #[must_use]
    pub fn owned_by(self, owner: Owner) -> Self { Self { owner: Some(owner), ..self } }

    #[must_use]
    pub fn helper(namespace: Namespace) -> Self { Self::new(namespace, "helper") }

    #[must_use]
    pub fn container_name(&self, name: impl fmt::Display) -> String { format!("{}.{self}.{name}", self.namespace) }

    #[must_use]
    pub fn labels(&self) -> HashMap<String, String> {
        let own = self.folder.iter().map(|folder| (Label::Folder, folder)).chain([(Label::Project, &self.name)]);
        self.owner.iter().flat_map(|owner| owner.labels(&self.namespace)).chain(self.namespace.keyed(own)).collect()
    }

    pub(crate) fn volume_labels(&self, identity: &str) -> HashMap<String, String> { self.labels().into_iter().chain(self.namespace.keyed([(Label::Name, identity)])).collect() }

    #[must_use]
    pub fn network(&self) -> NetworkCreateRequest {
        let options = [("enable_icc", "true"), ("gateway_mode_ipv4", "nat"), ("gateway_mode_ipv6", "nat")].map(|(option, value)| (format!("com.docker.network.bridge.{option}"), value.to_owned()));
        NetworkCreateRequest {
            name: self.external_network.clone().unwrap_or_else(|| format!("{}.{self}", self.namespace)),
            driver: Some("bridge".to_owned()),
            options: Some(options.into()),
            labels: Some(self.labels()),
            ..NetworkCreateRequest::default()
        }
    }

    #[must_use]
    pub fn owns<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.namespace.value(labels, Label::Project) == Some(&self.name)
    }

    pub(crate) fn conflict(&self, held: Option<&HashMap<String, String>>, foreign: ConflictOwner) -> Option<ConflictOwner> { self.namespace.conflict(Some(&self.labels()), held, foreign) }

    pub(crate) fn matches<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.owns(labels) && self.namespace.owner(labels) == self.owner.as_ref().map_or([None; 3], |owner| owner.values().map(Some))
    }

    #[must_use]
    pub fn owns_invocation<S>(&self, labels: Option<&HashMap<String, String, S>>, name: &str) -> bool
    where S: BuildHasher {
        self.namespace.value(labels, Label::Invocation) == Some(name) && self.matches(labels)
    }

    pub(crate) fn filter(&self) -> HashMap<String, Vec<String>> { filters("label", vec![format!("{}={self}", self.namespace.key(Label::Project))]) }

    fn network_peer(&self, held: &ContainerSummary) -> bool {
        match (self.namespace.owner(held.labels.as_ref()), &self.owner) {
            ([Some(home), Some(_), Some(engine)], Some(owner)) => owner.home == home && owner.engine == engine,
            _ => self.namespace.durable_project(held.labels.as_ref()).is_some_and(|name| self.network_peers.contains(name)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub time: Timestamp,
    pub containers: Vec<ContainerInspectResponse>,
    pub networks: Vec<Network>,
    pub network_members: BTreeMap<String, BTreeSet<String>>,
    pub network_peers: BTreeMap<String, String>,
    pub helpers: BTreeSet<String>,
    pub invocations: BTreeSet<String>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
    pub volumes_complete: bool,
    pub pending_restart: BTreeSet<String>,
    pub home: Option<String>,
    pub serving: BTreeSet<String>,
    pub ready: BTreeSet<String>,
    pub contents: BTreeMap<String, Contents>,
    pub retain_others: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Storage<'held> {
    pub kept: BTreeSet<&'held str>,
    pub removed: BTreeSet<&'held str>,
}

#[derive(Debug, Clone)]
pub(crate) struct Container {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) inspection: ContainerInspectResponse,
    pub(crate) contents: Contents,
}

impl Observation {
    pub(crate) fn current(&self) -> Vec<Container> {
        let current = self.containers.iter().filter_map(|inspection| {
            let (id, name) = (inspection.id.clone()?, name_of(inspection)?.to_owned());
            let contents = self.contents.get(&id).cloned().unwrap_or_default();
            Some(Container { id, name, inspection: inspection.clone(), contents })
        });
        current.collect()
    }

    #[must_use]
    pub fn revision(&self, name: &str) -> Option<&Digest> {
        let container = self.containers.iter().find(|container| name_of(container) == Some(name))?;
        self.contents.get(container.id.as_ref()?)?.revision()
    }

    #[must_use]
    pub fn lacks_volume(&self, name: &str) -> bool { self.volumes_complete && self.volumes.iter().all(|held| held.name != name) }

    #[must_use]
    pub fn storage<'held>(&self, container: &'held ContainerInspectResponse) -> Storage<'held> {
        let (kept, removed) = mounted_volumes(container).partition(|name| self.volumes.iter().any(|volume| volume.name == *name));
        Storage { kept, removed }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn project_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> {
        self.containers(project.filter()).await.map(|mut listed| {
            listed.retain(|held| project.namespace.value(held.labels.as_ref(), Label::Invocation).is_none());
            listed
        })
    }

    pub async fn observe_project(&self, project: &Project, bound: NonZero<usize>) -> Result<Observation, NEVec<DockerError>> {
        self.abandoned_finished(project).await?;
        let (time, prefix) = (Timestamp::now(), project.container_name(""));
        let managed = |held: &ContainerSummary| project.owns(held.labels.as_ref()) && project.namespace.value(held.labels.as_ref(), Label::Invocation).is_none();
        let inspecting = async {
            let listed = self.containers(HashMap::new()).await?;
            let owned = listed.iter().filter(|held| managed(held)).map(async |held| {
                let contents = self.contents(&project.namespace, held).await?;
                let container = self.container(summary_id(held)?).await?;
                Ok::<_, DockerError>(container.map(|container| (container.id.clone().map(|id| (id, contents)), container)))
            });
            let (contents, containers): (Vec<_>, Vec<_>) = run_bounded(owned.collect(), bound).await?.into_iter().flatten().unzip();
            Ok::<_, NEVec<DockerError>>((listed, containers, contents))
        };
        let networks = self.api().list_networks(None::<ListNetworksOptions>).map_err(|refused| NEVec::new(DockerError::from(refused)));
        let volumes = self.volume_inventory(HashMap::new()).map_err(NEVec::new);
        let (inspected, networks, volumes) = future::join3(inspecting, networks, volumes).await;
        let ((mut listed, containers, contents), networks, (mut volumes, volumes_complete)) = (inspected?, networks?, volumes?);

        listed.retain(|held| !managed(held) || containers.iter().any(|container| container.id == held.id));
        let owned = networks.iter().filter(|held| project.owns(held.labels.as_ref())).filter_map(|held| held.id.as_deref().zip(held.name.as_deref()));
        let network_members = owned.map(|(id, name)| (id.to_owned(), members(&listed, id, name).collect())).collect::<BTreeMap<_, BTreeSet<_>>>();
        let attached = network_members.values().flatten().collect::<BTreeSet<_>>();
        let joined = listed.iter().filter(|held| held.id.as_ref().is_some_and(|id| attached.contains(id)));
        let network_peers = joined.filter_map(|held| Some((held.id.clone()?, project.namespace.durable_project(held.labels.as_ref())?.to_owned()))).collect();
        let helper = Project::helper(project.namespace.clone());
        let temporary = |held: &&ContainerSummary| helper.matches(held.labels.as_ref()) && project.namespace.value(held.labels.as_ref(), Label::Invocation).is_none();
        let helpers = listed.iter().filter(temporary).filter_map(|held| held.id.clone()).collect();
        let invocations = listed.iter().filter(|held| names(held).any(|name| project.owns_invocation(held.labels.as_ref(), name))).filter_map(|held| held.id.clone()).collect();
        listed.retain(|held| names(held).any(|name| name.starts_with(&prefix)) || project.network_peer(held));
        volumes.retain(|held| held.name.starts_with(&prefix) || project.owns(Some(&held.labels)));
        let contents = contents.into_iter().flatten().collect();
        Ok(Observation { time, containers, networks, network_members, network_peers, helpers, invocations, listed, volumes, volumes_complete, contents, ..Observation::default() })
    }
}

pub(crate) async fn run_bounded<T>(attempts: Vec<impl Future<Output = Result<T, DockerError>>>, bound: NonZero<usize>) -> Result<Vec<T>, NEVec<DockerError>> {
    stream::iter(attempts).buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
}

pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub fn warn(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}
