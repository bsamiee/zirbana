use core::net::IpAddr;
use std::collections::BTreeSet;

use ipnet::IpNet;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Difference, Observation, Refusal, Resource, SyncStatus};
#[cfg(any(feature = "netbird", feature = "tailscale"))]
use zirbana_accounts::{Condition, Owner};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Routes {
    #[schemars(with = "BTreeSet<String>")]
    pub advertised: BTreeSet<IpNet>,
    #[schemars(with = "BTreeSet<String>")]
    pub enabled: BTreeSet<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Change {
    Approval(bool),
    Routes(BTreeSet<IpNet>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Peer {
    pub addresses: BTreeSet<IpAddr>,
    pub groups: BTreeSet<String>,
    pub connected: Option<bool>,
    pub approved: bool,
    #[schemars(with = "Option<String>")]
    pub expires: Option<Timestamp>,
    pub routes: Option<Routes>,
}

impl Peer {
    #[cfg(any(feature = "netbird", feature = "tailscale"))]
    pub(crate) fn observed(self, id: String, name: String, owner: Option<Owner>, obstacles: impl IntoIterator<Item = Option<String>>) -> Observation<Self> {
        let is_ready = self.connected == Some(true) && self.approved && !self.addresses.is_empty();
        let condition = obstacles.into_iter().flatten().next().map_or_else(|| is_ready.into(), Condition::Failed);
        Observation { name: Some(name), ..Observation::new(id.clone(), id, owner, condition, self) }
    }
}

impl Resource for Peer {
    type Change<'input> = Change;
    type Request<'input> = ();

    const KIND: &'static str = "mesh peer";

    fn compare(Observation { observed, .. }: &Observation<Self>, change: &Change, (): ()) -> Comparison {
        let difference = match (change, &observed.routes) {
            (Change::Approval(approved), _) => Difference::new("approved", approved, observed.approved),
            (Change::Routes(ranges), Some(routes)) => Difference::new("routes", prefixes(ranges), &routes.enabled),
            (Change::Routes(_), None) => return Comparison { refusal: Some(Refusal::Unsupported("the control plane does not expose this peer's routes")), ..Comparison::default() },
        };
        Comparison::of(SyncStatus::OutOfSync, difference)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn prefixes(ranges: &BTreeSet<IpNet>) -> BTreeSet<IpNet> { ranges.iter().map(IpNet::trunc).collect() }
