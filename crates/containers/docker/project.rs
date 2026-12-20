use core::hash::BuildHasher;
use core::iter;
use core::num::NonZero;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerCreateBody, ContainerSummary, NetworkCreateRequest};
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use zirbana_document::catalog::Service;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;
use zirbana_plan::folder::{EngineHome, OWN, Own, Subfolder, kept};

use crate::error::DockerError;
use crate::container::suffixed;
use crate::resources::cleared;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{}{_variant}", OWN)]
#[display(rename_all = "kebab-case")]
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

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const HELPER: &str = "helper";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Project {
    #[display("{backend}.{environment}")]
    Backend { backend: Name, environment: Name },
    #[display(
        "{}.{label}{}{}",
        zirbana_document::session::FIXTURE,
        home.iter().format_with("", |home, write| write(&format_args!(".{home}"))),
        scope.iter().format_with("", |scope, write| write(&format_args!(".{scope}")))
    )]
    Fixture { label: zirbana_document::session::Label, home: Option<SessionHome>, scope: Option<String> },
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
        let names = held.names.iter().flatten().map(|name| name.trim_start_matches('/'));
        match labelled(labels, Label::Application) {
            Some(process) if labelled(labels, Label::Session).is_some() && !logical.starts_with(OWN) => {
                let prefix = format!("{OWN}{self}.app.{process}");
                names.into_iter().any(|name| name == prefix || name.strip_prefix(&prefix).and_then(|suffix| suffix.strip_prefix('.')).is_some_and(|id| id.parse::<NonZero<usize>>().is_ok()))
            }
            _ if logical.starts_with(OWN) => names.into_iter().any(|actual| actual == logical),
            _ => self.container_address(labels).is_some_and(|expected| names.into_iter().any(|actual| actual == expected)),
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
                Err(absent)
                    if absent.kind() == io::ErrorKind::NotFound
                        && let Some(parent) = path.parent()
                        && let Some(child) = path.file_name() =>
                    Ok(canonical(parent)?.join(child)),
                reached => reached,
            }
        }
        let path = canonical(&std::path::absolute(kept(home, Own::In(Subfolder::Session)))?)?;
        Ok(Self(hex::encode(Hash::hash(path.as_os_str().as_encoded_bytes()))))
    }

    pub(crate) fn as_str(&self) -> &str { &self.0 }

    pub(crate) fn labels(&self, label: &str) -> [(Label, String); 3] { [(Label::Home, self.0.clone()), (Label::Session, label.to_owned()), (Label::Engine, env!("CARGO_PKG_VERSION").to_owned())] }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn project(backend: &Name, environment: &Name) -> Project { Project::Backend { backend: backend.clone(), environment: environment.clone() } }

#[must_use]
pub fn name(project: &Project, name: &Name) -> String { format!("{OWN}{project}.{name}") }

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
    NetworkCreateRequest { name: format!("{OWN}{project}"), driver: Some("bridge".to_owned()), labels: Some(labels(project)), ..NetworkCreateRequest::default() }
}

pub fn unit(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, Refusal> { suffixed(instance, unit).map(|called| name(project, &called)) }

pub fn containers(project: &Project, instance: &Name, services: &NEVec<Service>) -> Result<NEVec<String>, DockerError> {
    let names = services.nonempty_iter().map(|held| unit(project, instance, held.name)).collect::<NEVec<_>>();
    let refused = names.iter().filter_map(|name| name.as_ref().err().cloned()).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(DockerError::Refused(refused)))?;
    names.into_nonempty_iter().map(|name| name.map_err(|refusal| DockerError::Refused(nev![refusal]))).collect()
}

pub fn config_hash(body: &ContainerCreateBody) -> Result<String, DockerError> {
    let body = body.clone();
    let bytes = serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body })?;
    Ok(hex::encode(Hash::hash(&bytes)))
}

pub fn labelled<S>(labels: Option<&HashMap<String, String, S>>, key: Label) -> Option<&str>
where S: BuildHasher {
    labels?.get(key.to_string().as_str()).map(String::as_str)
}

#[must_use]
pub fn belongs<S>(held: Option<&HashMap<String, String, S>>, project: &Project) -> bool
where S: BuildHasher {
    labelled(held, Label::Project).is_some_and(|held| held == project.to_string())
}
