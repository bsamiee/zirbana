use core::hash::BuildHasher;
use core::iter;
use core::num::NonZero;
use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use bollard::models::{ContainerCreateBody, ContainerSummary, NetworkCreateRequest};
use hmac_sha256::Hash;
use itertools::Itertools;
use zirbana_document::error::Refusal;
use zirbana_document::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;

use crate::error::DockerError;
use crate::resources::cleared;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display, strum::IntoStaticStr)]
#[display("{}", self.key())]
#[strum(serialize_all = "kebab-case", prefix = "zirbana.", const_into_str)]
pub enum Label {
    Project,
    Name,
    ConfigHash,
    Image,
    Readiness,
    Probe,
    Lifetime,
    Renew,
    Time,
    Deadline,
    Expiry,
    Session,
    Home,
    Engine,
    Uploads,
    Tree,
    Build,
    Application,
    Release,
    Ingress,
    Member,
    Cutover,
}

impl Label {
    pub(crate) const fn key(self) -> &'static str { self.into_str() }
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const HELPER: &str = "helper";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Project {
    #[display("{backend}.{environment}")]
    Backend { backend: Name, environment: Name },
    #[display(
        "fixture.{label}{}{}",
        home.iter().format_with("", |home, write| write(&format_args!(".{home}"))),
        scope.iter().format_with("", |scope, write| write(&format_args!(".{scope}")))
    )]
    Fixture { label: zirbana_session::Label, home: Option<SessionHome>, scope: Option<String> },
    #[display("{}", HELPER)]
    Helper,
    #[display("registry")]
    Registry,
}

impl Project {
    #[must_use]
    pub fn current_container(&self, held: &ContainerSummary) -> bool {
        let labels = held.labels.as_ref();
        if !belongs(labels, self) {
            return false;
        }
        let Some(logical) = labelled(labels, Label::Name) else { return false };
        let mut names = held.names.iter().flatten().map(|name| name.strip_prefix('/').unwrap_or(name));
        let canonical_replica =
            |suffix: &str| matches!(suffix.as_bytes(), [b'1'..=b'9', digits @ ..] if digits.iter().all(u8::is_ascii_digit)) && suffix.parse::<NonZero<usize>>().is_ok();
        match labelled(labels, Label::Application) {
            Some(process) if labelled(labels, Label::Session).is_some() && !logical.starts_with(RESOURCE_PREFIX) => {
                let prefix = format!("{RESOURCE_PREFIX}{self}.app.{process}");
                names.any(|name| name == prefix || name.strip_prefix(&prefix).and_then(|suffix| suffix.strip_prefix('.')).is_some_and(canonical_replica))
            }
            _ if logical.starts_with(RESOURCE_PREFIX) => names.any(|actual| actual == logical) && logical.starts_with(&format!("{RESOURCE_PREFIX}{self}.")),
            _ => self.container_address(labels).is_some_and(|expected| names.any(|actual| actual == expected)),
        }
    }

    pub(crate) fn container_address(&self, labels: Option<&HashMap<String, String>>) -> Option<String> {
        let logical = labelled(labels, Label::Name)?.parse::<Id<{ Kind::Container }>>().ok()?;
        belongs(labels, self).then(|| name(self, logical.name()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub struct SessionHome(String);

impl SessionHome {
    pub fn new(home: EngineHome<'_>) -> Result<Self, DockerError> {
        fn canonical(path: &Path) -> io::Result<PathBuf> {
            match fs_err::canonicalize(path) {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => match (path.parent(), path.components().next_back()) {
                    (Some(parent), Some(Component::Normal(child))) => Ok(canonical(parent)?.join(child)),
                    (Some(parent), Some(Component::ParentDir)) => {
                        let mut resolved = canonical(parent)?;
                        resolved.pop();
                        Ok(resolved)
                    }
                    _ => Err(absent),
                },
                reached => reached,
            }
        }
        let path = canonical(&std::path::absolute(home.path(Location::Directory(Directory::Session)))?)?;
        Ok(Self(hex::encode(Hash::hash(path.as_os_str().as_encoded_bytes()))))
    }

    pub(crate) fn as_str(&self) -> &str { &self.0 }

    pub(crate) fn labels(&self, label: &str) -> [(Label, String); 3] { [(Label::Home, self.0.clone()), (Label::Session, label.to_owned()), (Label::Engine, env!("CARGO_PKG_VERSION").to_owned())] }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn project(backend: &Name, environment: &Name) -> Project { Project::Backend { backend: backend.clone(), environment: environment.clone() } }

#[must_use]
pub fn name(project: &Project, name: &Name) -> String { format!("{RESOURCE_PREFIX}{project}.{name}") }

#[must_use]
pub fn labels(project: &Project) -> HashMap<String, String> {
    let sessioned = match project {
        Project::Fixture { label, home, .. } => home.as_ref().map(|home| home.labels(label.as_ref())),
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => None,
    };
    iter::chain([(Label::Project, project.to_string())], sessioned.into_iter().flatten()).map(|(key, value)| (key.to_string(), value)).collect()
}

pub fn session_labels(home: EngineHome<'_>, label: &str) -> Result<HashMap<String, String>, DockerError> {
    Ok(SessionHome::new(home)?.labels(label).into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

#[must_use]
pub fn network(project: &Project) -> NetworkCreateRequest {
    NetworkCreateRequest { name: format!("{RESOURCE_PREFIX}{project}"), driver: Some("bridge".to_owned()), labels: Some(labels(project)), ..NetworkCreateRequest::default() }
}

pub fn unit(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, Refusal> { unit_name(instance, unit).map(|called| name(project, &called)) }

pub fn unit_name(instance: &Name, unit: Option<&str>) -> Result<Name, Refusal> { unit.map_or_else(|| Ok(instance.clone()), |suffix| Name::try_new(format!("{instance}-{suffix}"))) }

pub fn config_hash(body: &ContainerCreateBody) -> Result<String, DockerError> {
    let body = body.clone();
    fingerprint(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body })
}

pub(crate) fn fingerprint<T: serde::Serialize>(configuration: &T) -> Result<String, DockerError> {
    let mut body = serde_json::to_value(configuration)?;
    body.sort_all_objects();
    Ok(hex::encode(Hash::hash(&serde_json::to_vec(&body)?)))
}

pub fn labelled<S>(labels: Option<&HashMap<String, String, S>>, key: Label) -> Option<&str>
where S: BuildHasher {
    labels?.get(key.key()).map(String::as_str)
}

pub(crate) fn owns_scope(expected: Option<&HashMap<String, String>>, actual: Option<&HashMap<String, String>>) -> bool {
    labelled(expected, Label::Project).is_some_and(|project| labelled(actual, Label::Project) == Some(project))
        && [Label::Session, Label::Home, Label::Engine].into_iter().all(|key| labelled(actual, key).is_none_or(|owner| labelled(expected, key) == Some(owner)))
}

#[must_use]
pub fn belongs<S>(held: Option<&HashMap<String, String, S>>, project: &Project) -> bool
where S: BuildHasher {
    labelled(held, Label::Project).is_some_and(|held| held == project.to_string())
}
