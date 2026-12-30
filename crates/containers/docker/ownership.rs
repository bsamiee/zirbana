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

    pub(crate) fn drawn(&self, ports: impl IntoIterator<Item = NonZero<u16>>) -> Option<(String, String)> {
        let drawn = ports.into_iter().join(",");
        (!drawn.is_empty()).then(|| (self.key(Label::DrawnPorts), drawn))
    }

    pub(crate) fn owner<'held, S>(&self, labels: Option<&'held HashMap<String, String, S>>) -> [Option<&'held str>; 3]
    where S: BuildHasher {
        Owner::LABELS.map(|label| self.value(labels, label))
    }

    pub(crate) fn durable_project<'held>(&self, labels: Option<&'held HashMap<String, String>>) -> Option<&'held str> {
        self.value(labels, Label::Project).filter(|_| self.owner(labels) == [None; 3] && self.value(labels, Label::Invocation).is_none())
    }

    pub(crate) fn is_helper(&self, labels: Option<&HashMap<String, String>>) -> bool { self.durable_project(labels) == Some(Project::HELPER) }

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
    const HELPER: &str = "helper";

    #[must_use]
    pub fn new(namespace: Namespace, name: impl Into<String>) -> Self {
        Self { namespace, name: name.into(), owner: None, folder: None, journal: None, network_peers: BTreeSet::new(), external_network: None }
    }

    #[must_use]
    pub fn owned_by(self, owner: Owner) -> Self { Self { owner: Some(owner), ..self } }

    #[must_use]
    pub fn helper(namespace: Namespace) -> Self { Self::new(namespace, Self::HELPER) }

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
            enable_ipv6: Some(true),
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

    #[must_use]
    pub fn owns_invocation<S>(&self, labels: Option<&HashMap<String, String, S>>, name: &str) -> bool
    where S: BuildHasher {
        self.namespace.value(labels, Label::Invocation) == Some(name) && self.matches(labels)
    }

    pub(crate) fn manages(&self, labels: Option<&HashMap<String, String>>) -> bool { self.owns(labels) && self.namespace.value(labels, Label::Invocation).is_none() }

    pub(crate) fn is_network_peer(&self, labels: Option<&HashMap<String, String>>) -> bool {
        match (self.namespace.owner(labels), &self.owner) {
            ([Some(home), Some(_), Some(engine)], Some(owner)) => owner.home == home && owner.engine == engine,
            _ => self.namespace.durable_project(labels).is_some_and(|name| self.network_peers.contains(name)),
        }
    }

    pub(crate) fn matches<S>(&self, labels: Option<&HashMap<String, String, S>>) -> bool
    where S: BuildHasher {
        self.owns(labels) && self.namespace.owner(labels) == self.owner.as_ref().map_or([None; 3], |owner| owner.values().map(Some))
    }

    pub(crate) fn conflict(&self, held: Option<&HashMap<String, String>>, foreign: ConflictOwner) -> Option<ConflictOwner> { self.namespace.conflict(Some(&self.labels()), held, foreign) }

    pub(crate) fn filter(&self) -> HashMap<String, Vec<String>> { HashMap::from([("label".to_owned(), vec![format!("{}={self}", self.namespace.key(Label::Project))])]) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
pub struct SharedNetwork {
    pub owner: String,
    pub peer: String,
}

impl SharedNetwork {
    #[must_use]
    pub fn name(&self, namespace: &Namespace) -> String { format!("{namespace}.{}.{}", self.owner, self.peer) }
}

// --- [CONFLICTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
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
    #[must_use]
    pub fn name(&self) -> &str {
        let (Self::Container(name) | Self::Image(name) | Self::Network(name) | Self::Replacement(name) | Self::Volume(name)) = self;
        name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub name: String,
    pub owner: ConflictOwner,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictOwner {
    Container(Option<String>),
    Network(Option<String>),
    NetworkSettings(NEVec<String>),
    Session(Owner),
    ForeignEndpoint(String),
    ForeignNetwork { container: String },
    Volume,
    VolumeSettings(NEVec<String>),
    Replacement,
    Serving,
    Unselected(Resource),
    VolumeUser(String),
}

impl fmt::Display for Conflict {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, owner } = self;
        let mut outside = |kind: &str, id: Option<&String>| {
            write!(out, "the name `{name}` belongs to a {kind}{} outside this project: remove or rename it", id.map_or_default(|id| format!(" `{}`", id.get(..12).unwrap_or(id))))
        };
        match owner {
            ConflictOwner::Container(id) => outside("container", id.as_ref()),
            ConflictOwner::Network(id) => outside("network", id.as_ref()),
            ConflictOwner::Volume => outside("volume", None),
            ConflictOwner::Session(Owner { session, engine, .. }) => write!(out, "`{name}` belongs to the session `{session}` in scope `{engine}`. End that session, then repeat this"),
            ConflictOwner::NetworkSettings(settings) => {
                write!(out, "network `{name}` differs in {}. Stop its containers and remove it with `docker network rm {name}`, and the next plan creates it again", settings.iter().format(", "))
            }
            ConflictOwner::VolumeSettings(settings) =>
                write!(out, "volume `{name}` differs in {}, which Docker cannot change. Name another volume, or remove this one with its data", settings.iter().format(", ")),
            ConflictOwner::ForeignEndpoint(id) => write!(out, "network `{name}` has an endpoint of container `{id}` outside this change"),
            ConflictOwner::ForeignNetwork { container } => write!(out, "container `{container}` is attached to network `{name}`, which this project does not own"),
            ConflictOwner::Replacement => write!(out, "an unfinished replacement of `{name}` holds containers this change cannot settle"),
            ConflictOwner::Serving => write!(out, "clients still use both `{name}` and its predecessor"),
            ConflictOwner::VolumeUser(container) => write!(out, "volume `{name}` cannot be removed, as container `{container}` keeps using it"),
            ConflictOwner::Unselected(resource) => write!(out, "`{name}` needs a change of {resource}, which is not part of this selection"),
        }
    }
}
