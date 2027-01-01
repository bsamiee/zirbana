use core::hash::BuildHasher;
use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::Path;

use itertools::Itertools;
use serde::Deserialize;
use serde::de::{self, value::StrDeserializer};
use sha2::{Digest, Sha256};
use strum::VariantArray;
use url::Url;
use uuid::Uuid;
use zirbana::cluster::Cluster;
use zirbana::environment::Environment;
use zirbana::errors::InvalidValue;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference, Segment, ZoneId};
use zirbana_docker::{Label, Namespace, Project};
use zirbana_kubernetes::versions::Version;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::POOLER;
use zirbana_telemetry::TelemetryServer;

use crate::host::paths::{EngineHome, Location, path_digest};

// --- [VALUES] --------------------------------------------------------------------------

pub const NAMESPACE: Namespace = Namespace::new("zirbana");
pub(crate) const TELEMETRY_ALIAS: &str = "telemetry.internal";

const DIGITS: usize = 10;
const LABEL: usize = 63;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Component {
    Process { process: ProcessReference, replica: Option<NonZero<usize>> },
    Container(Id<{ Kind::Container }>),
    Service { instance: Name, role: ServiceRole },
    Ingress,
    Tunnel(ZoneId),
}

impl Component {
    pub fn read<S>(labels: Option<&HashMap<String, String, S>>) -> Option<Self>
    where S: BuildHasher {
        labelled(labels, WorkloadLabel::Component)?.parse().ok()
    }

    pub const fn app(&self) -> Option<&Name> { if let Self::Process { process, .. } = self { Some(process.app.name()) } else { None } }
    pub const fn is_copy(&self) -> bool { matches!(self, Self::Process { replica: Some(_), .. }) }
    pub fn label(&self) -> (String, String) { (NAMESPACE.key(WorkloadLabel::Component), self.to_string()) }

    pub(crate) fn program(&self) -> Option<Address> {
        match self {
            Self::Process { process, .. } => Some(process.into()),
            Self::Container(container) => Some(container.into()),
            Self::Service { .. } | Self::Ingress | Self::Tunnel(_) => None,
        }
    }
}

impl fmt::Display for Component {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", Address::from(self)) }
}

impl FromStr for Component {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { Self::try_from(&s.parse::<Address>()?) }
}

impl From<&Component> for Address {
    fn from(value: &Component) -> Self {
        match value {
            Component::Process { process, replica } => Self::from(process).join(replica.map(Segment::Replica)),
            Component::Container(id) => id.into(),
            Component::Service { instance, role } => Self::from(Segment::Instance(instance.clone())).join(role.segment()),
            Component::Ingress => Segment::Ingress.into(),
            Component::Tunnel(zone) => Self::from(zone).child(Segment::Tunnel),
        }
    }
}

impl TryFrom<&Address> for Component {
    type Error = InvalidValue;

    fn try_from(value: &Address) -> Result<Self, Self::Error> {
        let process = |app: &Name, name: &Name, replica| Self::Process { process: ProcessReference { app: app.clone().into(), process: name.clone() }, replica };
        match value.segments() {
            [Segment::App(app), Segment::Process(name)] => Ok(process(app, name, None)),
            [Segment::App(app), Segment::Process(name), Segment::Replica(replica)] => Ok(process(app, name, Some(*replica))),
            [Segment::Container(name)] => Ok(Self::Container(name.clone().into())),
            [Segment::Instance(instance), part @ ..] if let Some(&role) = ServiceRole::VARIANTS.iter().find(|role| role.segment().as_slice() == part) =>
                Ok(Self::Service { instance: instance.clone(), role }),
            [Segment::Ingress] => Ok(Self::Ingress),
            [Segment::Zone(domain), Segment::Tunnel] => Ok(Self::Tunnel(domain.clone().into())),
            _ => Err(InvalidValue::new("the address of what a container runs, such as `app:shop/process:web/replica:1`", value.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::VariantArray)]
pub enum ServiceRole {
    Server,
    Pooler,
}

impl ServiceRole {
    pub fn alias(self, instance: &Name) -> String {
        match self {
            Self::Server => instance.to_string(),
            Self::Pooler => format!("{instance}-{POOLER}"),
        }
    }

    pub fn container_name(self, project: &Project, instance: &Name) -> String { project.container_name(self.alias(instance)) }

    fn segment(self) -> Option<Segment> {
        match self {
            Self::Server => None,
            Self::Pooler => Some(Segment::Container(literal!(Name, POOLER))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum WorkloadLabel {
    Backend,
    Component,
    ServiceEngine,
    Release,
    Claim,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn project(backend: &Name, environment: &Name) -> Project { Project::new(NAMESPACE, format!("{backend}.{environment}")) }
pub fn checkout(backend: &Name, root: &Path) -> Project { Project { folder: Some(root.display().to_string()), ..project(backend, &checkout_environment(root)) } }

pub fn checkout_name(project: &Project) -> &str {
    let environment = project.name.split_once('.').map_or(project.name.as_str(), |(_, environment)| environment);
    environment.strip_prefix(LOCAL).and_then(|name| name.strip_prefix('-')).unwrap_or(environment)
}

pub fn labelled<S>(labels: Option<&HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&str>
where S: BuildHasher {
    NAMESPACE.value(labels, label)
}

pub fn home_identity(home: EngineHome<'_>) -> io::Result<String> {
    let path = std::path::absolute(home.path(Location::Sessions))?;
    let resolving = path.ancestors().find_map(|folder| match fs_err::canonicalize(folder) {
        Err(absent) if absent.kind() == ErrorKind::NotFound => None,
        resolved => Some(resolved.map(|real| (folder, real))),
    });
    let (folder, real) = resolving.ok_or(ErrorKind::NotFound)??;
    let resolved = real.join(path.strip_prefix(folder).map_err(io::Error::other)?).normalize_lexically().map_err(io::Error::other)?;
    Ok(hex::encode(Sha256::digest(resolved.as_os_str().as_encoded_bytes())))
}

pub(crate) fn preview(backend: &Name, name: impl fmt::Display) -> Project { Project::new(NAMESPACE, format!("{backend}.preview.{name}")) }
pub(crate) fn owner(project: &Project) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, project.name.as_bytes()) }
pub(crate) fn forwarding(project: &Project) -> String { Uuid::new_v5(&owner(project), b"forwarding").simple().to_string() }

pub(crate) fn declared_project(backend: &Name, environment: &Environment) -> Project {
    let name = environment.id.name();
    if environment.preview {
        preview(backend, name)
    } else {
        let project = project(backend, name);
        Project { journal: environment.is_observed().then(|| journal_labels(&project).into()), ..project }
    }
}

pub(crate) fn journal_labels(project: &Project) -> [String; 3] {
    let namespace = &project.namespace;
    [namespace.key(Label::Name), namespace.key(WorkloadLabel::Component), namespace.key(WorkloadLabel::Release)]
}

pub(crate) fn network_alias(project: &Project, workload: impl fmt::Display) -> String {
    match project.external_network {
        Some(_) => format!("{workload}.{}", checkout_name(project)),
        None => workload.to_string(),
    }
}

pub(crate) fn process_name(project: &Project, ProcessReference { app, process }: &ProcessReference, replica: Option<NonZero<usize>>) -> String {
    let replica = replica.map_or_default(|replica| format!(".{replica}"));
    project.container_name(format_args!("app.{}.{process}{replica}", app.name()))
}

pub(crate) fn service_engine<S>(labels: Option<&HashMap<String, String, S>>) -> Option<ServiceEngine>
where S: BuildHasher {
    ServiceEngine::deserialize(StrDeserializer::<de::value::Error>::new(labelled(labels, WorkloadLabel::ServiceEngine)?)).ok()
}

#[expect(clippy::expect_used, reason = "a host and a port form a URL")]
pub(crate) fn telemetry_endpoint() -> Url { format!("http://{TELEMETRY_ALIAS}:{}", TelemetryServer::PORT).parse().expect("the URL of the receiver of a session") }

#[expect(clippy::expect_used, reason = "`local` and a digest form a name for every folder")]
fn checkout_environment(root: &Path) -> Name {
    let (folder, digest) = (root.file_name().unwrap_or_default().display().to_string(), path_digest(root));
    let words = folder.split(|character: char| !character.is_ascii_alphanumeric()).filter(|word| !word.is_empty());
    let spelled = iter::once(LOCAL).chain(words).join("-").to_ascii_lowercase();
    let environment = (0..=spelled.len()).rev().find_map(|end| format!("{}-{digest}", spelled.get(..end)?.trim_end_matches('-')).parse::<Name>().ok());
    environment.expect("a checkout's name")
}

pub(crate) fn namespace_name(project: &Project, cluster: &Cluster) -> String { cluster.namespace.as_ref().map_or_else(|| label(project.name.replace('.', "--")), ToString::to_string) }
pub(crate) fn service_name(ProcessReference { app, process }: &ProcessReference) -> String { numbered_label(format!("{}--{process}", app.name())) }
pub(crate) fn version(namespace: &zirbana_kubernetes::Namespace, process: &ProcessReference, release: Uuid) -> Version { namespace.version(service_name(process), version_id(release)) }
pub(crate) fn named_version(namespace: &zirbana_kubernetes::Namespace, name: &str) -> Option<Version> { name.rsplit_once('-').map(|(program, id)| namespace.version(program, id)) }

pub(crate) fn version_id(release: Uuid) -> String {
    let mut release = release.simple().to_string();
    release.split_off(release.len() - DIGITS)
}

pub(crate) fn label(name: String) -> String { shortened(name, LABEL) }
pub(crate) fn numbered_label(name: String) -> String { shortened(name, LABEL - DIGITS - 1) }

fn shortened(name: String, longest: usize) -> String {
    if name.len() <= longest {
        return name;
    }
    let digest = hex::encode(Sha256::digest(name.as_bytes()));
    format!("{name:.*}-{digest:.DIGITS$}", longest - DIGITS - 1)
}
