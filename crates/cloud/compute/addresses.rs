use core::net::IpAddr;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::ProviderError;
use zirbana_accounts::{Comparison, Difference, Observation, Provider, Refusal, Resource, SyncStatus, is_same};

use crate::disks::{Attachment, Placement};
use crate::machines::Machine;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub moves_directly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Address {
    pub ip: Option<IpAddr>,
    pub assigned: Vec<Attachment>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Former<'input> {
    Machine(Placement<'input>),
    Gone(&'input str),
}

impl<'input> Former<'input> {
    const fn id(self) -> &'input str {
        match self {
            Self::Machine(place) => place.machine.identity.id.as_str(),
            Self::Gone(id) => id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::IntoStaticStr, strum::VariantNames)]
#[serde(rename_all = "kebab-case")]
pub enum Change<'input> {
    #[strum(serialize = "assigned")]
    Assign(Placement<'input>),
    #[strum(serialize = "assigned")]
    Move { from: &'input str, to: Placement<'input> },
    #[strum(serialize = "assigned")]
    Unassign(Placement<'input>),
}

impl<'input> Change<'input> {
    pub fn between(provider: Provider, capabilities: Capabilities, former: Option<Former<'input>>, target: Option<Placement<'input>>) -> impl Iterator<Item = Self> {
        let changes = match (former, target) {
            (Some(Former::Machine(place)), Some(to)) if is_same_interface(provider, &place, &to) => [None, Some(Self::Assign(to))],
            (Some(former), Some(to)) if capabilities.moves_directly => [Some(Self::Move { from: former.id(), to }), None],
            (Some(Former::Machine(place)), target) => [Some(Self::Unassign(place)), target.map(Self::Assign)],
            (Some(Former::Gone(_)) | None, target) => [None, target.map(Self::Assign)],
        };
        changes.into_iter().flatten()
    }
}

impl Address {
    #[must_use]
    pub fn is_at(&self, provider: Provider, machine: &str, interface: Option<&str>) -> bool {
        let is_within = |held: &Attachment| interface.is_none_or(|wanted| held.interface.as_deref().is_some_and(|held| is_interface_prefix(provider, wanted, held)));
        self.assigned.iter().any(|held| held.is_at(provider, machine, None) && is_within(held))
    }
}

impl Resource for Address {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider, capabilities: Capabilities) -> Comparison {
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let is_at = |interface| found.observed.is_at(provider, &place.machine.identity.id, interface);
        let resolved = resolve_interface(place, provider);
        let status = match (change, found.observed.assigned.as_slice(), resolved) {
            (Change::Unassign(_), ..) if !is_at(None) => SyncStatus::Synced,
            (_, _, Err(refusal)) => SyncStatus::Refused(refusal),
            (Change::Unassign(_), _, Ok(interface)) if is_at(interface) => SyncStatus::OutOfSync,
            (Change::Unassign(_), ..) => SyncStatus::Refused(Refusal::State("it is assigned at another interface")),
            (_, _, Ok(interface)) if is_at(interface) && found.observed.replaces.is_some() => SyncStatus::OutOfSync,
            (_, _, Ok(interface)) if is_at(interface) => SyncStatus::Synced,
            (_, [], _) => SyncStatus::OutOfSync,
            (Change::Move { from, .. }, [held], _) if held.is_at(provider, from, None) && capabilities.moves_directly => SyncStatus::OutOfSync,
            (Change::Move { from, .. }, [held], _) if held.is_at(provider, from, None) => SyncStatus::Refused(Refusal::Unsupported("the provider moves an address only after it is unassigned")),
            _ => SyncStatus::Refused(Refusal::State("it is assigned elsewhere")),
        };
        let place = Placement { interface: resolved.ok().flatten().or(place.interface), ..*place };
        let desired = match change {
            Change::Assign(_) | Change::Move { .. } => vec![place.slot()],
            Change::Unassign(_) => Vec::new(),
        };
        let occupied = place.occupied(&found.observed.assigned);
        let difference = match &found.observed.replaces {
            Some(former) if occupied == desired => Difference::new("replaces", None::<&str>, former),
            Some(_) | None => Difference::new("assigned", desired, occupied),
        };
        Comparison { is_changing: found.is_pending(), ..Comparison::of(status, difference) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus {
        match found.observed.assigned.as_slice() {
            [_, ..] => SyncStatus::Refused(Refusal::State("it is still assigned")),
            [] if found.is_pending() => SyncStatus::Progressing,
            [] => SyncStatus::OutOfSync,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_interface_prefix(provider: Provider, interface: &str, held: &str) -> bool {
    let mut parts = held.split('/');
    interface.split('/').all(|wanted| parts.next().is_some_and(|part| is_same(provider, wanted, part)))
}

fn is_same_interface(provider: Provider, former: &Placement<'_>, target: &Placement<'_>) -> bool {
    let [left, right] = [former, target].map(|place| resolve_interface(place, provider).ok().flatten());
    is_same(provider, &former.machine.identity.id, &target.machine.identity.id) && left.xor(right).is_none() && left.zip(right).is_none_or(|(left, right)| is_same(provider, left, right))
}

fn resolve_interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<Option<&'input str>, Refusal> {
    match (place.interface, place.machine.observed.interfaces.as_slice()) {
        (None, []) => Ok(None),
        (None, [only]) => Ok(Some(&only.id)),
        (None, several) if let Ok(primary) = several.iter().filter(|held| held.primary).exactly_one() => Ok(Some(&primary.id)),
        (Some(requested), held) if held.iter().any(|held| is_interface_prefix(provider, &held.id, requested)) => Ok(Some(requested)),
        _ => Err(Refusal::Invalid("select one of the machine's network interfaces")),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn require_interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<&'input str, ProviderError> {
    resolve_interface(place, provider).and_then(|held| held.ok_or(Refusal::Unsupported("it has no network interface"))).map_err(|refusal| provider.refuse(&place.machine.identity.id, refusal))
}
