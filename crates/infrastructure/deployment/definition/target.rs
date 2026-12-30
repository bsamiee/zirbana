use core::str::FromStr;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde_with::DeserializeFromStr;
use zirbana::environment::Environment;
use zirbana::errors::{InvalidValue, Refusal, Subject};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Declaration, Id, Kind, LOCAL, Origin};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::{Intent, placed};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::NativeNames;
use zirbana_service_manager::supervision::Manager;

use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Apps = BTreeSet<Id<{ Kind::App }>>;

#[derive(Debug, Clone, Default, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An environment's name, or local. Defaults to local")]
pub enum Target {
    #[default]
    Local,
    Named(Name),
}

impl FromStr for Target {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            LOCAL => Ok(Self::Local),
            name => Name::try_new(name).map(Self::Named),
        }
    }
}

impl Target {
    #[must_use]
    pub const fn name(&self) -> Option<&Name> {
        match self {
            Self::Local => None,
            Self::Named(name) => Some(name),
        }
    }

    pub(crate) fn selecting(&self, apps: &Apps) -> Result<Option<&Name>, DeploymentError> {
        match self {
            Self::Local if !apps.is_empty() =>
                Err(DeploymentError::Destination { name: LOCAL.to_owned(), reason: "local plans cover the services of every app. Name an environment to select apps".to_owned() }),
            Self::Local => Ok(None),
            Self::Named(name) => Ok(Some(name)),
        }
    }

    pub fn environment<'document>(&self, document: &'document Document) -> Result<Option<&'document Environment>, DeploymentError> { self.name().map(|name| environment(document, name)).transpose() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn machine<'environment>(environment: &'environment Environment, id: &Id<{ Kind::Machine }>) -> Result<&'environment Machine, DeploymentError> {
    let undeclared = || DeploymentError::Undeclared { kind: Kind::Machine, name: id.name().clone(), held: environment.machines.iter().map(|machine| machine.id.name().clone()).collect() };
    environment.machines.iter().find(|machine| machine.id == *id).ok_or_else(undeclared)
}

pub(crate) fn environment<'document>(document: &'document Document, name: &Name) -> Result<&'document Environment, DeploymentError> {
    document.environment(name).ok_or_else(|| DeploymentError::Undeclared {
        kind: Kind::Environment,
        name: name.clone(),
        held: document.environments.iter().map(|item| item.id.name().clone()).collect(),
    })
}

pub(crate) fn placement(document: &Document, named: &Environment, native: &NativeNames) -> Result<Intent, DeploymentError> {
    placed(document, named, native).map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) })
}

pub(crate) fn local_resources(document: &Document, native: &NativeNames) -> Result<Resources, DeploymentError> { local_intent(document, native).map(|intent| intent.resources) }

pub(crate) fn local_intent(document: &Document, native: &NativeNames) -> Result<Intent<(), ServiceEngine>, DeploymentError> {
    let own = document.declarations(None).into_iter().filter(|declaration| declaration.at.subject == Subject::Local);
    let refusals = own.filter_map(|declaration| unavailable(&declaration, &BTreeSet::new())).collect();
    let intent = NEVec::try_from_vec(refusals).map_or_else(|| Intent::local(document, Manager::LOCAL, native), Err);
    intent.map_err(|refusals| DeploymentError::Refused { refusals, environment: None })
}

pub(crate) fn unavailable(declaration: &Declaration<'_>, hosted: &BTreeSet<Address>) -> Option<Refusal> {
    let Declaration { address, at, origin, .. } = declaration;
    let reason = match (address.kind(), origin) {
        (Kind::Tunnel, Origin::Existing(_)) => "a tunnel serves the routes the engine writes to it, which changes it. `adopt` takes it over",
        (Kind::Container, Origin::Existing(_) | Origin::Adopt(_)) => "Docker fixes the labels and settings of a container when it creates it, so nothing can take over one made elsewhere",
        (Kind::Daemon, Origin::Existing(_) | Origin::Adopt(_)) => "a service manager records no owner of a unit, so nothing can tell one made elsewhere from another tool's",
        (Kind::Instance, Origin::Existing(_) | Origin::Adopt(_)) if !hosted.contains(address) =>
            "a self-hosted server runs in a container, and Docker cannot hand over one made elsewhere. Name a hosted server",
        (Kind::Network | Kind::Subnet | Kind::Gateway, origin) if origin.mark().is_some() =>
            "`mark` takes back no network. Under the former names of backend, environment and network, the engine finds the ones it made without `adopt`",
        _ => return None,
    };
    Some(at.clone().refuse(reason))
}
