use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "netbird", feature = "tailscale"))]
use zirbana_accounts::Owner;
use zirbana_accounts::{Comparison, Difference, Observation, Provider, Refusal, Resource};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Routes {
    #[schemars(with = "BTreeSet<String>")]
    pub advertised: BTreeSet<IpNet>,
    #[schemars(with = "BTreeSet<String>")]
    pub enabled: BTreeSet<IpNet>,
}

impl Routes {
    pub fn after(&self, change: &BTreeMap<IpNet, bool>) -> Result<BTreeSet<IpNet>, Refusal> {
        let prefixes = change.iter().map(|(range, enabled)| (range.trunc(), *enabled)).collect::<BTreeMap<_, _>>();
        change.iter().all(|(range, enabled)| prefixes.get(&range.trunc()) == Some(enabled)).ok_or(Refusal::Invalid("one prefix cannot be enabled and withdrawn together"))?;
        let unchanged = self.enabled.iter().copied().filter(|range| !prefixes.contains_key(range));
        Ok(unchanged.chain(prefixes.iter().filter_map(|(&range, &enabled)| enabled.then_some(range))).collect())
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
    pub(crate) fn observe(self, id: String, name: String, owner: Option<Owner>, failure: Option<String>) -> Observation<Self> {
        let ready = self.connected == Some(true) && self.approved && !self.addresses.is_empty() && failure.is_none();
        Observation { name: Some(name), failure, ..Observation::new(id.clone(), id, owner, ready, self) }
    }

    fn difference(&self, change: &Change) -> Result<Option<Difference>, Refusal> {
        match change {
            Change::Approval(approved) => Ok((*approved != self.approved).then(|| Difference::new("approved", approved, self.approved))),
            Change::Routes(edits) => {
                let routes = self.routes.as_ref().ok_or(Refusal::Unsupported("the control plane does not expose this peer's routes"))?;
                let desired = routes.after(edits)?;
                Ok((desired != routes.enabled).then(|| Difference::new("routes", desired, &routes.enabled)))
            }
        }
    }
}

impl Resource for Peer {
    type Change<'input> = Change;
    type Request<'input> = ();

    const KIND: &'static str = "mesh peer";

    fn compare(peer: &Observation<Self>, change: &Change, _: Provider, (): ()) -> Comparison {
        match peer.observed.difference(change) {
            Ok(difference) => Comparison { differences: Vec::from_iter(difference), ..Comparison::default() },
            Err(refusal) => Comparison { refusal: Some(refusal), ..Comparison::default() },
        }
    }
}
