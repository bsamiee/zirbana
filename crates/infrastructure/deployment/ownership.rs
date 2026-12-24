use core::hash::BuildHasher;
use core::iter;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::reference::LOCAL;
use zirbana_docker::projects::{Namespace, Owner};
use zirbana_docker::{Label, Project};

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
pub fn fixture(owner: Owner) -> Project { Project::new(NAMESPACE, format!("fixture.{}.{}", owner.session, owner.home)).owned_by(owner) }

#[must_use]
pub fn reaper(home: &str, engine: &str) -> String { Project::new(NAMESPACE, "reaper").container_name(hex::encode(Hash::hash(format!("{home}\n{engine}").as_bytes()))) }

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
