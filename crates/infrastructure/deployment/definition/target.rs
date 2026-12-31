use core::str::FromStr;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde_with::DeserializeFromStr;
use zirbana::declaration::Declaration;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, Origin};
use zirbana::values::View;
use zirbana_placement::placement::Intent;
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
    pub(crate) fn selecting(&self, apps: &Apps) -> Result<Option<&Name>, DeploymentError> {
        match self {
            Self::Local if !apps.is_empty() => Err(DeploymentError::refused(LOCAL, "local plans cover the services of every app. Name an environment to select apps")),
            Self::Local => Ok(None),
            Self::Named(name) => Ok(Some(name)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn local_resources(document: &Document, native: &NativeNames) -> Result<Resources, DeploymentError> { local_intent(document, native).map(|intent| intent.resources) }

pub(crate) fn local_intent(document: &Document, native: &NativeNames) -> Result<Intent<()>, DeploymentError> {
    let view = View::local(document);
    let own = view.declarations().into_iter().filter(|declaration| declaration.at.subject == view.site().subject);
    let refusals = own.filter_map(|declaration| unavailable(&declaration, &BTreeSet::new())).collect();
    let intent = NEVec::try_from_vec(refusals).map_or_else(|| Intent::local(document, Manager::LOCAL, native), Err);
    intent.map_err(DeploymentError::from)
}

pub(crate) fn unavailable(declaration: &Declaration<'_>, hosted: &BTreeSet<Address>) -> Option<Refusal> {
    let Declaration { address, at, origin, .. } = declaration;
    let reason = match (address.kind(), origin) {
        (Kind::Tunnel, Origin::Existing(_)) => "a tunnel serves the routes the engine writes to it, which changes it. `adopt` takes it over",
        (Kind::Container, Origin::Existing(_) | Origin::Adopt { .. }) => "Docker fixes the labels and settings of a container when it creates it, so nothing can take over one made elsewhere",
        (Kind::Daemon, Origin::Existing(_) | Origin::Adopt { .. }) => "a service manager records no owner of a unit, so nothing can tell one made elsewhere from another tool's",
        (Kind::Instance, Origin::Existing(_) | Origin::Adopt { .. }) if !hosted.contains(address) =>
            "a self-hosted server runs in a container, and Docker cannot hand over one made elsewhere. Name a hosted server",
        (Kind::Network | Kind::Subnet | Kind::Gateway, origin) if origin.mark().is_some() =>
            "`mark` takes back no network. Under the former names of backend, environment and network, the engine finds the ones it made without `adopt`",
        _ => return None,
    };
    Some(at.clone().refuse(reason))
}
