use core::net::IpAddr;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Difference, Observation, Refusal, Resource, SyncStatus};
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::{Provider, ProviderError};

use crate::attachments::{Attachment, Change, Placement, is_within, removal};
use crate::machines::Machine;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Address {
    pub ip: Option<IpAddr>,
    pub attached: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressFamily<'input> {
    Ipv4,
    Ipv6(Option<SubnetRange<'input>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubnetRange<'input> {
    pub subnet: &'input str,
    pub endpoint: Endpoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Machine,
    LoadBalancer,
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub family: AddressFamily<'input>,
    pub machine: Option<&'input Observation<Machine>>,
}

impl Request<'_> {
    #[cfg(any(feature = "azure", feature = "digitalocean"))]
    fn check_regional(&self, provider: Provider) -> Result<(), ProviderError> {
        match self.family {
            AddressFamily::Ipv4 | AddressFamily::Ipv6(None) => Ok(()),
            AddressFamily::Ipv6(Some(range)) => Err(provider.refuse(range.subnet, Refusal::Unsupported("a public IPv6 address belongs to a region and no subnet"))),
        }
    }
}

impl Resource for Address {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const KIND: &'static str = "address";
    const MANAGED: &'static [&'static str] = &["attached"];

    fn compare(address: &Observation<Self>, change: &Change<'_>, (): ()) -> Comparison {
        let Self { attached, replaces, .. } = &address.observed;
        let Change::Attach { to, from } = change else { return change.compare(address, attached, true, None) };
        let (to, obstacle) = network_interface(to).map_or_else(|refusal| (*to, Some(refusal)), |interface| (Placement { interface, ..*to }, None));
        let comparison = Change::Attach { to, from: *from }.compare(address, attached, true, obstacle);
        match replaces {
            Some(former) if comparison.differences.is_empty() =>
                Comparison { is_changing: address.is_pending(), ..Comparison::of(SyncStatus::OutOfSync, Difference::new("replaces", None::<&str>, former)) },
            Some(_) | None => comparison,
        }
    }

    fn removal(address: &Observation<Self>) -> SyncStatus { removal(address, &address.observed.attached) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn network_interface<'input>(place: &Placement<'input>) -> Result<Option<&'input str>, Refusal> {
    match (place.interface, place.machine.observed.interfaces.as_slice()) {
        (None, []) => Ok(None),
        (None, [only]) => Ok(Some(&only.id)),
        (None, interfaces) if let Ok(primary) = interfaces.iter().filter(|interface| interface.primary).exactly_one() => Ok(Some(&primary.id)),
        (Some(requested), interfaces) if interfaces.iter().any(|interface| is_within(&interface.id, requested)) => Ok(Some(requested)),
        _ => Err(Refusal::Invalid("select one of the machine's network interfaces")),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn require_interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<&'input str, ProviderError> {
    network_interface(place).and_then(|interface| interface.ok_or(Refusal::Unsupported("it has no network interface"))).map_err(|refusal| provider.refuse(&place.machine.identity.id, refusal))
}
