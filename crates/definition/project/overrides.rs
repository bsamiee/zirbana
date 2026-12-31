use std::collections::BTreeMap;

use zirbana_rollouts::rollout::Strategy;

use crate::names::{Key, text};
use crate::quantities::Duration;
use crate::reference::{Id, Kind, Origin, RecordedAddress};
use crate::schema::{builder, record};
use crate::values::Expression;

// --- [MODULES] -------------------------------------------------------------------------

mod endpoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "What differs for one app where it runs.", transform = builder(&["app"]))]
pub struct Override {
    #[schemars(description = "App receiving the overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Values that replace those of the app's settings under the same keys, each of the same type.")]
    pub settings: BTreeMap<Key, Expression> = BTreeMap::new(),
    #[schemars(description = "Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere.")]
    pub resources: BTreeMap<Key, Binding> = BTreeMap::new(),
    #[schemars(description = "How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop.")]
    pub rollout: Option<Strategy<Duration>> = None,
}

impl Override {
    pub fn without_rollout(&self) -> Option<Self> { (!self.settings.is_empty() || !self.resources.is_empty()).then(|| Self { rollout: None, ..self.clone() }) }
}

// --- [BINDINGS]

#[record]
#[schemars(description = "Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere.")]
pub enum Binding {
    #[schemars(description = "Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object.")]
    Existing(ObjectName),
    #[schemars(description = "Database or bucket on that server to take over. The engine then manages it as one it created.")]
    Adopt(ObjectName),
    #[schemars(description = "Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`.")]
    Granted(RecordedAddress),
    #[schemars(description = "Endpoint of an object nobody manages here.")]
    Endpoint(ExternalEndpoint),
}

impl Binding {
    pub fn origin(&self) -> Option<Origin> {
        match self {
            Self::Existing(name) => Some(Origin::Existing(name.to_string())),
            Self::Adopt(name) => Some(Origin::Adopt { id: name.to_string(), mark: None }),
            Self::Granted(_) | Self::Endpoint(_) => None,
        }
    }

    pub(crate) fn owner(&self) -> Option<DataOwner> {
        match self {
            Self::Existing(_) | Self::Adopt(_) => None,
            Self::Granted(contract) => Some(contract.producer.clone().into()),
            Self::Endpoint(endpoint) => Some(endpoint.owner.clone()),
        }
    }

    pub(crate) const fn keeps_schema(&self) -> bool {
        match self {
            Self::Existing(_) | Self::Granted(_) | Self::Endpoint(ExternalEndpoint { schema: SchemaAuthority::Read, .. }) => true,
            Self::Adopt(_) | Self::Endpoint(ExternalEndpoint { schema: SchemaAuthority::Reconcile, .. }) => false,
        }
    }
}

text! {
    ObjectName(
        named "the name of a database or bucket on its server, such as `ledger`: any text without `/`, `?`, `#` and line breaks, which clients read differently in a URL",
        r"[^/?#\x00-\x1F\x7F]+"
    ) where |name: &str| !matches!(name, "." | "..");
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use endpoint::{DataOwner, EndpointAuthority, ExternalEndpoint, SchemaAuthority, TeamName};
pub(crate) use endpoint::{EndpointField, uncertified};
