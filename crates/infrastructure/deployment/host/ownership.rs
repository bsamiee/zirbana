use core::hash::BuildHasher;
use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::Path;

use itertools::Itertools;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;
use zirbana::daemon::ROUTER;
use zirbana::environment::Environment;
use zirbana::errors::InvalidValue;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference, Segment, ZoneId};
use zirbana_docker::{Label, Namespace, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::POOLER;
use zirbana_telemetry::TelemetryServer;

use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX, path_digest};

// --- [VALUES] --------------------------------------------------------------------------

pub const NAMESPACE: Namespace = Namespace::new("zirbana");

pub(crate) const TELEMETRY_ALIAS: &str = "telemetry.internal";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LABELS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum WorkloadLabel {
    Backend,
    Component,
    ServiceEngine,
    Release,
    Claim,
}

// --- [COMPONENTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Component {
    Process { process: ProcessReference, replica: Option<NonZero<usize>> },
    Container(Id<{ Kind::Container }>),
    Service { instance: Name, role: ServiceRole },
    Ingress,
    Tunnel(ZoneId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::VariantArray)]
pub enum ServiceRole {
    Server,
    Pooler,
    Router,
}

impl Component {
    pub fn read<S>(labels: Option<&HashMap<String, String, S>>) -> Option<Self>
    where S: BuildHasher {
        labelled(labels, WorkloadLabel::Component)?.parse().ok()
    }

    pub fn label(&self) -> (String, String) { (NAMESPACE.key(WorkloadLabel::Component), self.to_string()) }

    pub const fn app(&self) -> Option<&Name> { if let Self::Process { process, .. } = self { Some(process.app.name()) } else { None } }

    pub const fn is_copy(&self) -> bool { matches!(self, Self::Process { replica: Some(_), .. }) }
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
        let process = |app: &Name, name: &Name, replica| Ok(Self::Process { process: ProcessReference { app: app.clone().try_into()?, process: name.clone() }, replica });
        let service = |instance: &Name, role| Ok(Self::Service { instance: instance.clone(), role });
        match value.segments() {
            [Segment::App(app), Segment::Process(name)] => process(app, name, None),
            [Segment::App(app), Segment::Process(name), Segment::Replica(replica)] => process(app, name, Some(*replica)),
            [Segment::Container(name)] => name.clone().try_into().map(Self::Container),
            [Segment::Instance(instance)] => service(instance, ServiceRole::Server),
            [Segment::Instance(instance), Segment::Container(name)] if name.as_ref() == POOLER => service(instance, ServiceRole::Pooler),
            [Segment::Instance(instance), Segment::Container(name)] if name.as_ref() == ROUTER => service(instance, ServiceRole::Router),
            [Segment::Ingress] => Ok(Self::Ingress),
            [Segment::Zone(domain), Segment::Tunnel] => Ok(Self::Tunnel(domain.clone().into())),
            _ => Err(InvalidValue::new("the address of what a container runs, such as `app:shop/process:web/replica:1`", value.to_string())),
        }
    }
}

impl FromStr for Component {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { Self::try_from(&s.parse::<Address>()?) }
}

impl fmt::Display for Component {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", Address::from(self)) }
}

impl ServiceRole {
    pub const fn of(engine: ServiceEngine) -> &'static [Self] {
        match engine {
            ServiceEngine::Postgres => &[Self::Server, Self::Pooler],
            ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared =>
                &[Self::Server],
        }
    }

    pub fn alias(self, instance: &Name) -> String {
        match self {
            Self::Server => instance.to_string(),
            Self::Pooler => format!("{instance}-{POOLER}"),
            Self::Router => format!("{}-{POOLER}", router(instance)),
        }
    }

    pub fn container_name(self, project: &Project, instance: &Name) -> String { project.container_name(self.alias(instance)) }

    fn segment(self) -> Option<Segment> {
        match self {
            Self::Server => None,
            Self::Pooler => Some(Segment::Container(literal!(Name, POOLER))),
            Self::Router => Some(Segment::Container(literal!(Name, ROUTER))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROJECTS]

pub fn project(backend: &Name, environment: &Name) -> Project { Project::new(NAMESPACE, format!("{backend}.{environment}")) }

pub(crate) fn declared_project(backend: &Name, environment: &Environment) -> Project {
    let name = environment.id.name();
    if environment.preview {
        let project = Project::new(NAMESPACE, format!("{backend}.preview.{name}"));
        Project { network_peers: [ingress_project(&project).name.clone()].into(), ..project }
    } else {
        let project = project(backend, name);
        Project { journal: environment.is_observed().then(|| journal_labels(&project).into()), ..project }
    }
}

pub(crate) fn journal_labels(project: &Project) -> [String; 3] {
    let namespace = &project.namespace;
    [namespace.key(Label::Name), namespace.key(WorkloadLabel::Component), namespace.key(WorkloadLabel::Release)]
}

pub(crate) fn ingress_project(project: &Project) -> Cow<'_, Project> {
    match project.name.split_once(".preview.") {
        Some((backend, _)) => Cow::Owned(Project::new(NAMESPACE, format!("{backend}.preview.ingress"))),
        None => Cow::Borrowed(project),
    }
}

pub(crate) fn owner(project: &Project) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, project.name.as_bytes()) }

pub(crate) fn forwarding(project: &Project) -> String { Uuid::new_v5(&owner(project), b"forwarding").simple().to_string() }

pub fn checkout(backend: &Name, root: &Path) -> Project { Project { folder: Some(root.display().to_string()), ..project(backend, &checkout_environment(root)) } }

pub fn checkout_name(project: &Project) -> &str {
    let environment = project.name.split_once('.').map_or(project.name.as_str(), |(_, environment)| environment);
    environment.strip_prefix(LOCAL).and_then(|name| name.strip_prefix('-')).unwrap_or(environment)
}

pub fn network_alias(project: &Project, workload: impl fmt::Display) -> String {
    match project.external_network {
        Some(_) => format!("{workload}.{}", checkout_name(project)),
        None => workload.to_string(),
    }
}

#[expect(clippy::expect_used, reason = "`local` and a digest form a name for every folder")]
fn checkout_environment(root: &Path) -> Name {
    let (folder, digest) = (root.file_name().unwrap_or_default().display().to_string(), path_digest(root));
    let words = folder.split(|character: char| !character.is_ascii_alphanumeric()).filter(|word| !word.is_empty());
    let spelled = iter::once(LOCAL).chain(words).join("-").to_ascii_lowercase();
    let environment = (0..=spelled.len()).rev().find_map(|end| Name::try_new(format!("{}-{digest}", spelled.get(..end)?.trim_end_matches('-'))).ok());
    environment.expect("a checkout's name")
}

#[expect(clippy::expect_used, reason = "a host and a port form a URL")]
pub(crate) fn telemetry_endpoint() -> Url { format!("http://{TELEMETRY_ALIAS}:{}", TelemetryServer::PORT).parse().expect("the URL of the receiver of a session") }

// --- [CONTAINERS]

pub(crate) fn process_name(project: &Project, ProcessReference { app, process }: &ProcessReference, replica: Option<NonZero<usize>>) -> String {
    let replica = replica.map_or_default(|replica| format!(".{replica}"));
    format!("{RESOURCE_PREFIX}{project}.app.{}.{process}{replica}", app.name())
}

pub(crate) fn router(instance: &Name) -> String { format!("{instance}-{ROUTER}") }

// --- [LABELS]

pub fn labelled<S>(labels: Option<&HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&str>
where S: BuildHasher {
    NAMESPACE.value(labels, label)
}

pub fn service_engine<S>(labels: Option<&HashMap<String, String, S>>) -> Option<ServiceEngine>
where S: BuildHasher {
    labelled(labels, WorkloadLabel::ServiceEngine)?.parse().ok()
}

pub fn has_same_owner<S>(left: Option<&HashMap<String, String, S>>, right: Option<&HashMap<String, String, S>>) -> bool
where S: BuildHasher {
    [Label::Session, Label::Home, Label::Engine].into_iter().all(|label| labelled(left, label) == labelled(right, label))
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
