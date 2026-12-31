use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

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

impl Routes {
    pub(crate) fn after(&self, change: &BTreeMap<IpNet, bool>) -> Result<BTreeSet<IpNet>, Refusal> {
        let prefixes = change.iter().map(|(range, enables)| (range.trunc(), *enables)).collect::<BTreeMap<_, _>>();
        change.iter().all(|(range, enables)| prefixes.get(&range.trunc()) == Some(enables)).ok_or(Refusal::Invalid("one prefix cannot be enabled and withdrawn together"))?;
        let unchanged = self.enabled.iter().filter(|range| !prefixes.contains_key(range));
        Ok(unchanged.chain(prefixes.iter().filter(|(_, enables)| **enables).map(|(range, _)| range)).copied().collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Change {
    Approval(bool),
    Routes(BTreeMap<IpNet, bool>),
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

    pub(crate) fn routed(&self, change: &BTreeMap<IpNet, bool>) -> Result<BTreeSet<IpNet>, Refusal> {
        self.routes.as_ref().ok_or(Refusal::Unsupported("the control plane does not expose this peer's routes"))?.after(change)
    }
}

impl Resource for Peer {
    type Change<'input> = Change;
    type Request<'input> = ();

    const KIND: &'static str = "mesh peer";

    fn compare(Observation { observed, .. }: &Observation<Self>, change: &Change, (): ()) -> Comparison {
        let compared = match change {
            Change::Approval(approved) => Ok(Difference::new("approved", approved, observed.approved)),
            Change::Routes(edits) => observed.routed(edits).map(|desired| Difference::new("routes", desired, observed.routes.as_ref().map(|routes| &routes.enabled))),
        };
        compared.map_or_else(|refusal| Comparison { refusal: Some(refusal), ..Comparison::default() }, |difference| Comparison::of(SyncStatus::OutOfSync, difference))
    }
}
