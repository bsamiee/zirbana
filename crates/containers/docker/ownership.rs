use core::{fmt, hash::BuildHasher, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use bollard::models::NetworkCreateRequest;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LABELS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, derive_more::From)]
#[from(String)]
pub struct Namespace(Cow<'static, str>);

impl Namespace {
    pub const fn new(name: &'static str) -> Self { Self(Cow::Borrowed(name)) }

    pub fn key(&self, label: impl Into<&'static str>) -> String { format!("{self}.{}", label.into()) }

    pub fn value<'held, S>(&self, labels: Option<&'held HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&'held str>
    where S: BuildHasher {
        labels?.get(&self.key(label)).map(String::as_str)
    }

    pub(crate) fn keyed<V: Into<String>>(&self, stated: impl IntoIterator<Item = (Label, V)>) -> impl Iterator<Item = (String, String)> {
        stated.into_iter().map(|(label, value)| (self.key(label), value.into()))
    }

    pub(crate) fn drawn(&self, ports: impl IntoIterator<Item = NonZero<u16>>) -> Option<(String, String)> {
        let drawn = ports.into_iter().join(",");
        (!drawn.is_empty()).then(|| (self.key(Label::DrawnPorts), drawn))
    }

    pub(crate) fn durable_project<'held>(&self, labels: Option<&'held HashMap<String, String>>) -> Option<&'held str> {
        self.value(labels, Label::Project).filter(|_| Owner::read(self, labels).is_none() && self.value(labels, Label::Invocation).is_none())
    }

    pub(crate) fn is_helper(&self, labels: Option<&HashMap<String, String>>) -> bool { self.durable_project(labels) == Some(Project::HELPER) }

    pub(crate) fn conflict(&self, requested: Option<&HashMap<String, String>>, held: Option<&HashMap<String, String>>, id: Option<&str>) -> Option<ConflictReason> {
        let (is_ours, of_owner) = (self.value(held, Label::Project) == self.value(requested, Label::Project), Owner::LABELS.map(|label| self.key(label)));
        let agrees = || requested.into_iter().flatten().filter(|(key, _)| !of_owner.contains(key)).all(|(key, value)| held.and_then(|held| held.get(key)) == Some(value));
        match Owner::read(self, held) {
            Some(owner) if is_ours && Owner::read(self, requested).as_ref() != Some(&owner) => Some(ConflictReason::Session(owner)),
            _ if is_ours && agrees() => None,
            _ => Some(ConflictReason::Outside(id.map(str::to_owned))),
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
    Liveness,
    Contents,
    Revision,
    Manager,
    Replacement,
    Time,
    Renew,
    Deadline,
    Drain,
    Network,
    Endpoint,
    DrawnPorts,
    Home,
    Session,
    Engine,
    Folder,
    Ipv4Only,
}

// --- [PROJECTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Owner {
    pub home: String,
    pub session: String,
    pub engine: String,
}

impl Owner {
    const LABELS: [Label; 3] = [Label::Home, Label::Session, Label::Engine];

    pub(crate) fn read<S>(namespace: &Namespace, labels: Option<&HashMap<String, String, S>>) -> Option<Self>
    where S: BuildHasher {
        let [home, session, engine] = Self::LABELS.map(|label| namespace.value(labels, label).map(str::to_owned));
        Some(Self { home: home?, session: session?, engine: engine? })
    }

    pub fn labels(&self, namespace: &Namespace) -> HashMap<String, String> { namespace.keyed(Self::LABELS.into_iter().zip([&self.home, &self.session, &self.engine])).collect() }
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
    const HELPER: &str = "helper";

    pub fn new(namespace: Namespace, name: impl Into<String>) -> Self {
        Self { namespace, name: name.into(), owner: None, folder: None, journal: None, network_peers: BTreeSet::new(), external_network: None }
    }

    pub fn owned_by(self, owner: Owner) -> Self { Self { owner: Some(owner), ..self } }

    pub fn helper(namespace: Namespace) -> Self { Self::new(namespace, Self::HELPER) }

    pub fn container_name(&self, name: impl fmt::Display) -> String { format!("{}.{self}.{name}", self.namespace) }

    pub fn labels(&self) -> HashMap<String, String> {
        let own = self.folder.iter().map(|folder| (Label::Folder, folder)).chain([(Label::Project, &self.name)]);
        self.owner.iter().flat_map(|owner| owner.labels(&self.namespace)).chain(self.namespace.keyed(own)).collect()
    }

    pub(crate) fn volume_labels(&self, identity: &str) -> HashMap<String, String> { self.labels().into_iter().chain(self.namespace.keyed([(Label::Name, identity)])).collect() }

    pub fn network(&self) -> NetworkCreateRequest {
        let options = [("enable_icc", "true"), ("gateway_mode_ipv4", "nat"), ("gateway_mode_ipv6", "nat")].map(|(option, value)| (format!("com.docker.network.bridge.{option}"), value.to_owned()));
        NetworkCreateRequest {
            name: self.external_network.clone().unwrap_or_else(|| format!("{}.{self}", self.namespace)),
            driver: Some("bridge".to_owned()),
            enable_ipv6: Some(true),
            options: Some(options.into()),
            labels: Some(self.labels()),
            ..NetworkCreateRequest::default()
        }
    }

    pub fn owns<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.namespace.value(labels, Label::Project) == Some(&self.name)
    }

    pub fn owns_invocation<S>(&self, labels: Option<&HashMap<String, String, S>>, name: &str) -> bool
    where S: BuildHasher {
        self.namespace.value(labels, Label::Invocation) == Some(name) && self.matches(labels)
    }

    pub(crate) fn manages(&self, labels: Option<&HashMap<String, String>>) -> bool { self.owns(labels) && self.namespace.value(labels, Label::Invocation).is_none() }

    pub(crate) fn is_network_peer(&self, labels: Option<&HashMap<String, String>>) -> bool {
        match (Owner::read(&self.namespace, labels), &self.owner) {
            (Some(held), Some(owner)) => owner.home == held.home && owner.engine == held.engine,
            (Some(_) | None, _) => self.namespace.durable_project(labels).is_some_and(|name| self.network_peers.contains(name)),
        }
    }

    pub(crate) fn matches<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.owns(labels) && Owner::read(&self.namespace, labels) == self.owner
    }

    pub(crate) fn conflict(&self, held: Option<&HashMap<String, String>>, id: Option<&str>) -> Option<ConflictReason> { self.namespace.conflict(Some(&self.labels()), held, id) }

    pub(crate) fn filter(&self) -> HashMap<String, Vec<String>> { HashMap::from([("label".to_owned(), vec![format!("{}={self}", self.namespace.key(Label::Project))])]) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
pub struct SharedNetwork {
    pub owner: String,
    pub peer: String,
}

impl SharedNetwork {
    pub fn name(&self, namespace: &Namespace) -> String { format!("{namespace}.{}.{}", self.owner, self.peer) }
}

// --- [CONFLICTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub enum Resource {
    #[display("container `{_0}`")]
    Container(String),
    #[display("image `{_0}`")]
    Image(String),
    #[display("network `{_0}`")]
    Network(String),
    #[display("the replacement of container `{_0}`")]
    Replacement(String),
    #[display("volume `{_0}`")]
    Volume(String),
}

impl Resource {
    pub fn name(&self) -> &str {
        let (Self::Container(name) | Self::Image(name) | Self::Network(name) | Self::Replacement(name) | Self::Volume(name)) = self;
        name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub resource: Resource,
    pub reason: ConflictReason,
}

impl Conflict {
    pub(crate) fn over(resource: Resource, reason: Option<ConflictReason>) -> Result<(), Self> { reason.map_or(Ok(()), |reason| Err(Self { resource, reason })) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictReason {
    Outside(Option<String>),
    Session(Owner),
    Settings(NEVec<String>),
    User(String),
    Attached { network: String },
    Replacement,
    Serving,
    Unselected(Resource),
}

impl fmt::Display for Conflict {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { resource, reason } = self;
        let name = resource.name();
        match reason {
            ConflictReason::Outside(id) => {
                let id = id.as_deref().map_or_default(|id| format!(" with the ID `{}`", id.get(..12).unwrap_or(id)));
                write!(out, "{resource}{id} belongs to somebody outside this project: remove or rename it")
            }
            ConflictReason::Session(Owner { session, engine, .. }) => write!(out, "{resource} belongs to the session `{session}` in scope `{engine}`. End that session, then repeat this"),
            ConflictReason::Settings(settings) if matches!(resource, Resource::Volume(_)) =>
                write!(out, "{resource} differs in {}, which Docker cannot change. Name another volume, or remove this one with its data", settings.iter().format(", ")),
            ConflictReason::Settings(settings) => {
                write!(out, "{resource} differs in {}. Stop its containers and remove it with `docker network rm {name}`, and the next plan creates it again", settings.iter().format(", "))
            }
            ConflictReason::User(container) => write!(out, "{resource} is in use by container `{container}`, which this change leaves alone"),
            ConflictReason::Attached { network } => write!(out, "{resource} is attached to network `{network}`, which this project does not own"),
            ConflictReason::Replacement => write!(out, "an unfinished replacement of `{name}` holds containers this change cannot settle"),
            ConflictReason::Serving => write!(out, "clients still use both `{name}` and its predecessor"),
            ConflictReason::Unselected(needed) => write!(out, "{resource} needs a change of {needed}, which is not part of this selection"),
        }
    }
}
