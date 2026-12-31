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
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        let spec = match self.spec {
            PartSpec::RouteTable { routes } => {
                let routes = routes.into_iter().map(|(destination, target)| {
                    let target = match target {
                        RouteTarget::Machine(machine) => RouteTarget::Machine(rewritten::<{ Kind::Machine }>(machine, rewriter)),
                        RouteTarget::Peering(peer) => RouteTarget::Peering(rewritten::<{ Kind::Network }>(peer, rewriter)),
                        RouteTarget::InternetGateway | RouteTarget::NatGateway => target,
                    };
                    (destination, target)
                });
                PartSpec::RouteTable { routes: routes.collect() }
            }
            spec @ (PartSpec::Network { .. } | PartSpec::Subnet { .. } | PartSpec::Firewall { .. } | PartSpec::NatGateway { .. } | PartSpec::Peering | PartSpec::IpForwarding) => spec,
        };
        Self { spec, ..self }
    }
}

#[stored(Copy)]
pub struct NetworkDetails {
    pub default: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn rewritten<const KIND: Kind>(name: String, rewriter: &mut impl Rewriter) -> String
where Id<KIND>: zirbana::reference::Rewrite {
    Id::<KIND>::parse_name(&name).map_or(name, |id| zirbana::reference::Rewrite::rewritten(id, rewriter).name().to_string())
}
