use core::hash::BuildHasher;
use core::iter;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::reference::LOCAL;
use zirbana_docker::projects::{Namespace, Owner};
use zirbana_docker::{Docker, Host, Label, Project};

use crate::host::paths::{Directory, EngineHome, Location, path_digest};

// --- [VALUES] --------------------------------------------------------------------------

pub const NAMESPACE: Namespace = Namespace::new("zirbana");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum WorkloadLabel {
    Application,
    Ingress,
    ServiceEngine,
    Release,
    Build,
    Tree,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum CheckoutDocker {
    Empty,
    Legacy,
    Bound { daemon: String, socket: String, legacy: bool },
}

#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    #[error("could not read or write checkout ownership at `{}`. Keep the checkout records until its Docker daemon is identified", .path.display())]
    Record { path: PathBuf, source: io::Error },
    #[error("checkout `{}` uses Docker daemon `{expected}`, last reached at `{socket}`. Select its socket with DOCKER_HOST. The selected daemon is {observed}", .root.display())]
    Daemon { root: PathBuf, expected: String, socket: String, observed: String },
    #[error("the Docker daemon for checkout `{}` did not report its native ID. Select a socket reporting an ID before changing Docker workloads", .root.display())]
    Identity { root: PathBuf },
    #[error("checkout `{}` has no recorded Docker daemon or visible resources. Select its original DOCKER_HOST or start in another checkout", .root.display())]
    Legacy { root: PathBuf },
    #[error("could not finish Docker cleanup for checkout `{}`. Rerun `zirbana prune` with the original Docker socket selected by DOCKER_HOST", .root.display())]
    Cleanup { root: PathBuf, source: Box<crate::DeploymentError> },
    #[error("incomplete Docker volume list for `{}`. Records remain at `{}`. Restore the original daemon and rerun `zirbana prune`", .root.display(), .records.display())]
    Volumes { root: PathBuf, records: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl CheckoutDocker {
    pub(crate) fn initialize(folder: &Path) -> io::Result<()> {
        let path = folder.with_file_name(".docker.json");
        if !fs_err::exists(folder)? && !fs_err::exists(&path)? {
            zirbana_filesystem::replace(&path, 0o600, serde_json::to_vec(&Self::Empty)?.as_slice())?;
        }
        Ok(())
    }

    pub(crate) async fn read(records: &Path) -> Result<Self, CheckoutError> {
        let path = records.join(".docker.json");
        match fs_err::tokio::read(&path).await {
            Ok(bytes) => zirbana::decoding::read(&bytes).map_err(|source| CheckoutError::Record { path, source: io::Error::new(ErrorKind::InvalidData, source) }),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(Self::Legacy),
            Err(source) => Err(CheckoutError::Record { path, source }),
        }
    }

    pub(crate) fn require(&self, root: &Path, id: Option<&str>) -> Result<(), CheckoutError> {
        let Self::Bound { daemon, socket, .. } = self else { return Ok(()) };
        let id = id.filter(|text| !text.is_empty());
        (id == Some(daemon.as_str())).then_some(()).ok_or_else(|| CheckoutError::Daemon {
            root: root.to_owned(),
            expected: daemon.clone(),
            socket: socket.clone(),
            observed: id.unwrap_or("unavailable or unidentified").to_owned(),
        })
    }

    pub(crate) fn bind(&mut self, (records, root): (&Path, &Path), (docker, id): (&Docker, Option<&str>), (requested, observed): (bool, bool)) -> Result<(), CheckoutError> {
        let socket = docker_socket(docker);
        let legacy = match self {
            Self::Empty if !requested && !observed => return Ok(()),
            Self::Legacy if !observed && requested => return Err(CheckoutError::Legacy { root: root.to_owned() }),
            Self::Legacy if !observed => return Ok(()),
            Self::Bound { socket: recorded, .. } if *recorded == socket => return Ok(()),
            Self::Bound { legacy, .. } => *legacy,
            Self::Legacy => true,
            Self::Empty => false,
        };
        let daemon = id.filter(|text| !text.is_empty()).ok_or_else(|| CheckoutError::Identity { root: root.to_owned() })?.to_owned();
        let path = records.join(".docker.json");
        let updated = Self::Bound { daemon, socket, legacy };
        let bytes = serde_json::to_vec(&updated).map_err(|source| CheckoutError::Record { path: path.clone(), source: source.into() })?;
        zirbana_filesystem::replace(&path, 0o600, bytes.as_slice()).map_err(|source| CheckoutError::Record { path, source })?;
        *self = updated;
        Ok(())
    }
}

fn docker_socket(docker: &Docker) -> String {
    match docker.host() {
        Host::Socket(path) | Host::VirtualMachine(path) => format!("unix://{}", path.display()),
        _ => "an unidentified socket".to_owned(),
    }
}

#[must_use]
pub fn project(backend: &Name, environment: &Name) -> Project { Project::new(NAMESPACE, format!("{backend}.{environment}")) }

pub(crate) fn owner(project: &Project) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, project.to_string().as_bytes()) }

#[must_use]
#[expect(clippy::expect_used, reason = "`local` and a digest form a name for every folder")]
pub fn checkout(backend: &Name, root: &Path) -> Project {
    let (folder, digest) = (root.file_name().unwrap_or_default().display().to_string(), path_digest(root));
    let words = folder.split(|character: char| !character.is_ascii_alphanumeric()).filter(|word| !word.is_empty());
    let spelled = iter::once(LOCAL).chain(words).join("-").to_ascii_lowercase();
    let environment = (0..=spelled.len()).rev().find_map(|end| Name::try_new(format!("{}-{digest}", spelled.get(..end)?.trim_end_matches('-'))).ok());
    Project { folder: Some(root.display().to_string()), ..project(backend, &environment.expect("a checkout's name")) }
}

#[must_use]
pub fn fixture(owner: Owner, scope: Option<&str>) -> Project {
    let Owner { home, session, engine: _ } = &owner;
    let scope = scope.map_or_default(|scope| format!(".{scope}"));
    Project::new(NAMESPACE, format!("fixture.{session}.{home}{scope}")).owned_by(owner)
}

pub fn unit(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, InvalidValue> { unit_name(instance, unit).map(|name| project.container_name(name)) }

pub fn unit_name(instance: &Name, unit: Option<&str>) -> Result<Name, InvalidValue> { unit.map_or_else(|| Ok(instance.clone()), |suffix| Name::try_new(format!("{instance}-{suffix}"))) }

pub fn labelled<S>(labels: Option<&HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&str>
where S: BuildHasher {
    NAMESPACE.value(labels, label)
}

#[must_use]
pub fn has_same_owner<S>(left: Option<&HashMap<String, String, S>>, right: Option<&HashMap<String, String, S>>) -> bool
where S: BuildHasher {
    [Label::Session, Label::Home, Label::Engine].into_iter().all(|label| labelled(left, label) == labelled(right, label))
}

pub fn home_identity(home: EngineHome<'_>) -> io::Result<String> {
    fn canonical(path: &Path) -> io::Result<PathBuf> {
        match fs_err::canonicalize(path) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => match (path.parent(), path.components().next_back()) {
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
    Ok(hex::encode(Hash::hash(path.as_os_str().as_encoded_bytes())))
}

pub fn session(home: EngineHome<'_>, engine: &str, session: &str) -> io::Result<Owner> { Ok(Owner { home: home_identity(home)?, session: session.to_owned(), engine: engine.to_owned() }) }
