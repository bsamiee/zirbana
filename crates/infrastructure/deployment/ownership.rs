use core::hash::BuildHasher;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use hmac_sha256::Hash;
use zirbana::errors::Refusal;
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::names::Name;
use zirbana_docker::projects::{Namespace, Owner};
use zirbana_docker::{Label, Project};

// --- [VALUES] --------------------------------------------------------------------------

pub const NAMESPACE: Namespace = Namespace::new("zirbana");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum WorkloadLabel {
    Application,
    Ingress,
    Member,
    Release,
    Build,
    Tree,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn project(backend: &Name, environment: &Name) -> Project { Project::new(NAMESPACE, format!("{backend}.{environment}")) }

#[must_use]
pub fn fixture(owner: Owner, scope: Option<&str>) -> Project {
    let Owner { home, session, engine: _ } = &owner;
    let scope = scope.map_or_default(|scope| format!(".{scope}"));
    Project::new(NAMESPACE, format!("fixture.{session}.{home}{scope}")).owned_by(owner)
}

pub fn unit(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, Refusal> { unit_name(instance, unit).map(|name| project.container_name(name)) }

pub fn unit_name(instance: &Name, unit: Option<&str>) -> Result<Name, Refusal> { unit.map_or_else(|| Ok(instance.clone()), |suffix| Name::try_new(format!("{instance}-{suffix}"))) }

pub fn labelled<S>(labels: Option<&HashMap<String, String, S>>, label: impl Into<&'static str>) -> Option<&str>
where S: BuildHasher {
    NAMESPACE.value(labels, label)
}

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

pub fn session(home: EngineHome<'_>, session: &str) -> io::Result<Owner> { Ok(Owner { home: home_identity(home)?, session: session.to_owned(), engine: env!("CARGO_PKG_VERSION").to_owned() }) }
