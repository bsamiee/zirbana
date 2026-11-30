use core::hash::BuildHasher;
use core::iter;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, NetworkCreateRequest};
use hmac_sha256::Hash;
use itertools::Itertools as _;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _, nev};
use zirbana_document::{Name, Refusal, Service};
use zirbana_plan::OWN;

use crate::DockerError;
use crate::container::{cleared, suffixed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{}{_variant}", OWN)]
#[display(rename_all = "kebab-case")]
pub enum Label {
    Project,
    Name,
    ConfigHash,
    Image,
    Lifetime,
    Renew,
    Time,
    Deadline,
    Session,
    Engine,
    Uploads,
    Tree,
    Build,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const HELPER: &str = "helper";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Project {
    #[display("{backend}.{environment}")]
    Backend { backend: Name, environment: Name },
    #[display("{}.{label}{}", zirbana_document::FIXTURE, own.iter().format_with("", |(pid, handle), write| write(&format_args!(".{pid}.{handle}"))))]
    Fixture { label: zirbana_document::Label, own: Option<(u32, u64)> },
    #[display("{}", HELPER)]
    Helper,
    #[display("registry")]
    Registry,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn project(backend: &Name, environment: &Name) -> Project { Project::Backend { backend: backend.clone(), environment: environment.clone() } }

#[must_use]
pub fn name(project: &Project, name: &Name) -> String { format!("{OWN}{project}.{name}") }

#[must_use]
pub fn labels(project: &Project) -> HashMap<String, String> {
    let sessioned = match project {
        Project::Fixture { label, own: _ } => vec![(Label::Session, label.to_string()), (Label::Engine, env!("CARGO_PKG_VERSION").to_owned())],
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => Vec::new(),
    };
    iter::chain([(Label::Project, project.to_string())], sessioned).map(|(key, value)| (key.to_string(), value)).collect()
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
    let key = Label::Project.to_string();
    held.and_then(|stated| stated.get(&key)) == labels(project).get(&key)
}
