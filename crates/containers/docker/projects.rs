pub mod plan;
pub mod removal;
pub mod replacement;

use core::convert::identity;
use core::fmt;
use core::hash::BuildHasher;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerSummary, Network, NetworkCreateRequest, Volume};
use bollard::query_parameters::ListNetworksOptions;
use futures::{StreamExt, TryFutureExt, future, stream};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use validated::Validated;

use crate::client::Docker;
use crate::containers::summary_id;
use crate::errors::{ConflictOwner, DockerError};
use crate::networks::Membership;
use crate::volumes::Inventory;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::From)]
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

    pub(crate) fn accepts(&self, requested: Option<&HashMap<String, String>>, held: Option<&HashMap<String, String>>) -> bool {
        let is_unowned = self.owner(held) == [None; 3];
        let owner = Owner::LABELS.map(|label| self.key(label));
        let mut others = requested.into_iter().flatten().filter(|(key, _)| !owner.contains(key));
        (is_unowned || self.owner(held) == self.owner(requested))
            && self.value(held, Label::Project) == self.value(requested, Label::Project)
            && others.all(|(key, value)| held.and_then(|held| held.get(key)) == Some(value))
    }

    pub(crate) fn holder(&self, requested: Option<&HashMap<String, String>>, held: Option<&HashMap<String, String>>, foreign: ConflictOwner) -> ConflictOwner {
        let is_ours = self.value(held, Label::Project) == self.value(requested, Label::Project) && self.owner(held) != self.owner(requested);
        match self.owner(held).map(|label| label.filter(|_| is_ours).map(str::to_owned)) {
            [Some(home), Some(session), Some(engine)] => ConflictOwner::Session(Owner { home, session, engine }),
            _ => foreign,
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
    Readiness,
    Uploads,
    Manager,
    Replacement,
    Predecessor,
    Time,
    Renew,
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

    fn values(&self) -> [&str; 3] { [&self.home, &self.session, &self.engine] }

    #[must_use]
    pub fn labels(&self, namespace: &Namespace) -> HashMap<String, String> { namespace.keyed(Self::LABELS.into_iter().zip(self.values())).collect() }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{name}")]
pub struct Project {
    pub namespace: Namespace,
    pub name: String,
    pub owner: Option<Owner>,
    pub folder: Option<String>,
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
        let own = self.folder.iter().map(|folder| (Label::Folder, folder)).chain([(Label::Project, &self.name)]);
        self.owner.iter().flat_map(|owner| owner.labels(&self.namespace)).chain(self.namespace.keyed(own)).collect()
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

    #[must_use]
    pub fn owns<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.namespace.value(labels, Label::Project) == Some(&self.name)
    }

    pub(crate) fn holder(&self, held: Option<&HashMap<String, String>>, foreign: ConflictOwner) -> ConflictOwner { self.namespace.holder(Some(&self.labels()), held, foreign) }

    pub(crate) fn shares(&self, labels: Option<&HashMap<String, String>>) -> bool { self.namespace.accepts(Some(&self.labels()), labels) }

    pub(crate) fn matches<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.owns(labels) && self.namespace.owner(labels) == self.owner.as_ref().map_or([None; 3], |owner| owner.values().map(Some))
    }

    pub(crate) fn filter(&self) -> HashMap<String, Vec<String>> { filters("label", vec![format!("{}={self}", self.namespace.key(Label::Project))]) }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub time: Timestamp,
    pub containers: Vec<ContainerInspectResponse>,
    pub networks: Vec<Network>,
    pub network_members: BTreeMap<String, BTreeSet<String>>,
    pub helpers: BTreeSet<String>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
    pub volumes_complete: bool,
    pub pending_restart: BTreeSet<String>,
    pub home: Option<String>,
    pub serving: BTreeSet<String>,
    pub ready: BTreeSet<String>,
    pub retain_others: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn project_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> { self.containers(project.filter()).await }

    async fn inspected_containers(&self, ids: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Vec<ContainerInspectResponse>, NEVec<DockerError>> {
        each(ids.iter().map(|id| self.container(id)).collect(), bound).await.map(|held| held.into_iter().flatten().collect())
    }

    async fn project_networks(&self, project: &Project, bound: NonZero<usize>) -> Result<(Vec<Network>, Vec<Membership>), NEVec<DockerError>> {
        let networks = self.api().list_networks(None::<ListNetworksOptions>).await.map_err(DockerError::from)?;
        let owned = networks.iter().filter(|held| project.owns(held.labels.as_ref())).filter_map(|held| held.id.clone()).collect::<Vec<_>>();
        let inspect = async || each(owned.iter().map(|id| self.network(id)).collect(), bound).await.map(|held| held.into_iter().flatten().collect::<Vec<_>>());
        let memberships = self.memberships(inspect).await?;
        Ok((networks, memberships))
    }

    async fn project_volumes(&self, project: &Project, prefix: &str) -> Result<Inventory, NEVec<DockerError>> {
        let named = self.volume_inventory(filters("name", vec![format!("^{prefix}")]));
        let (named, labelled) = future::join(named, self.volume_inventory(project.filter())).await;
        Validated::from(named).map2(Validated::from(labelled), Inventory::joined).ok()
    }

    pub async fn observe_project(&self, project: &Project, bound: NonZero<usize>) -> Result<Observation, NEVec<DockerError>> {
        let (time, prefix) = (Timestamp::now(), regex_syntax::escape(&project.container_name("")));
        let inspecting = async {
            let owned = self.project_containers(project).await?;
            let ids = owned.iter().map(|held| summary_id(held).map(str::to_owned)).collect::<Result<BTreeSet<_>, _>>()?;
            self.inspected_containers(&ids, bound).await
        };
        let listing = self.containers(filters("name", vec![format!("^/{prefix}")])).map_err(NEVec::from);
        let (inspected, named, joined, stored) = future::join4(inspecting, listing, self.project_networks(project, bound), self.project_volumes(project, &prefix)).await;
        let observed = Validated::from(inspected).map4(Validated::from(named), Validated::from(joined), Validated::from(stored), |containers, listed, (networks, memberships), inventory| {
            (containers, listed, networks, memberships, inventory)
        });
        let observed = observed.ok().map_err(|failures| failures.into_nonempty_iter().flat_map(identity).collect::<NEVec<_>>());
        let (mut containers, listed, mut networks, memberships, Inventory { volumes, is_complete }) = observed?;

        let ids = |held: &[ContainerInspectResponse]| held.iter().filter_map(|held| held.id.clone()).collect::<BTreeSet<_>>();
        let members = |owner: &Project| memberships.iter().flat_map(|membership| membership.owned_by(owner)).cloned().collect::<BTreeSet<_>>();
        let unread = &members(project) - &ids(&containers);
        let arrived = self.inspected_containers(&unread, bound).await?;
        let gone = &unread - &ids(&arrived);
        containers.extend(arrived);

        let helpers = members(&Project::helper(project.namespace.clone()));
        let remaining = |membership: Membership| (membership.id, membership.members.into_keys().filter(|member| !gone.contains(member)).collect());
        let network_members = memberships.into_iter().map(remaining).collect::<BTreeMap<_, _>>();
        networks.retain(|held| !project.owns(held.labels.as_ref()) || held.id.as_ref().is_some_and(|id| network_members.contains_key(id)));
        Ok(Observation { time, containers, networks, network_members, helpers, listed, volumes, volumes_complete: is_complete, ..Observation::default() })
    }
}

pub(crate) async fn each<T>(attempts: Vec<impl Future<Output = Result<T, DockerError>>>, bound: NonZero<usize>) -> Result<Vec<T>, NEVec<DockerError>> {
    stream::iter(attempts).buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
}

pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub fn warn(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}
