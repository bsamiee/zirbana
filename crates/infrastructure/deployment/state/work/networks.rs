use std::collections::BTreeMap;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana::network::Provider;
use zirbana::reference::{Id, Kind, Origin, Rewriter};
use zirbana_virtual_networks::topology::{PartSpec, RouteTarget};

use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkPart {
    #[serde(flatten)]
    pub spec: PartSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

impl NetworkPart {
    pub(crate) fn destinations(&self) -> impl Iterator<Item = IpNet> {
        if let PartSpec::RouteTable { routes } = &self.spec { Some(routes) } else { None }.into_iter().flat_map(BTreeMap::keys).copied()
    }

    pub(crate) const fn has_object(&self) -> bool { matches!(self.spec, PartSpec::Network { .. } | PartSpec::Subnet { .. } | PartSpec::NatGateway { .. }) }

    pub(crate) const fn is_empty_table(&self) -> bool { matches!(&self.spec, PartSpec::RouteTable { routes } if routes.is_empty()) }
}

impl zirbana::reference::Rewrite<Infrastructure> for NetworkPart {
    fn rewritten(mut self, rewriter: &mut impl Rewriter) -> Self {
        let targets = if let PartSpec::RouteTable { routes } = &mut self.spec { Some(routes.values_mut()) } else { None };
        targets.into_iter().flatten().for_each(|target| match target {
            RouteTarget::Machine(name) => rename::<{ Kind::Machine }>(name, rewriter),
            RouteTarget::Peering(name) => rename::<{ Kind::Network }>(name, rewriter),
            RouteTarget::InternetGateway | RouteTarget::NatGateway => (),
        });
        self
    }
}

#[stored(Copy)]
pub struct NetworkDetails {
    pub default: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn rename<const KIND: Kind>(name: &mut String, rewriter: &mut impl Rewriter)
where Id<KIND>: zirbana::reference::Rewrite {
    if let Ok(id) = Id::<KIND>::parse_name(name) {
        *name = zirbana::reference::Rewrite::rewritten(id, rewriter).name().to_string();
    }
}
