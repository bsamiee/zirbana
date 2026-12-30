use core::net::IpAddr;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::ProviderError;
use zirbana_accounts::{Comparison, Difference, Observation, Provider, Refusal, Resource, SyncStatus, is_same};

use crate::attachments::{Attachment, Move, Placement, Position, Slot};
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

    pub(crate) const fn place(&self) -> &Placement<'input> {
        match self {
            Self::Assign(place) | Self::Move { to: place, .. } | Self::Unassign(place) => place,
        }
    }

    fn status(&self, address: &Address, provider: Provider, capabilities: Capabilities) -> SyncStatus {
        let slot = self.place().slot();
        let is_at = |interface| address.is_at(provider, Slot { interface, ..slot });
        match (self, resolve_interface(self.place(), provider)) {
            (Self::Unassign(_), _) if !is_at(None) => SyncStatus::Synced,
            (_, Err(refusal)) => SyncStatus::Refused(refusal),
            (Self::Unassign(_), Ok(interface)) if is_at(interface) => SyncStatus::OutOfSync,
            (Self::Unassign(_), Ok(_)) => SyncStatus::Refused(Refusal::State("it is assigned at another interface")),
            (Self::Assign(_) | Self::Move { .. }, Ok(interface)) if is_at(interface) && address.replaces.is_none() => SyncStatus::Synced,
            (Self::Assign(_) | Self::Move { .. }, Ok(interface)) if is_at(interface) => SyncStatus::OutOfSync,
            (Self::Assign(_) | Self::Move { .. }, Ok(_)) if address.assigned.is_empty() => SyncStatus::OutOfSync,
            (Self::Move { from, .. }, Ok(_))
                if capabilities.moves_directly
                    && let [attachment] = address.assigned.as_slice()
                    && attachment.is_at(provider, Slot { machine: from, .. }) =>
                SyncStatus::OutOfSync,
            (Self::Move { .. }, Ok(_)) if !capabilities.moves_directly => SyncStatus::Refused(Refusal::Unsupported("the provider moves an address only after it is unassigned")),
            (Self::Assign(_) | Self::Move { .. }, Ok(_)) => SyncStatus::Refused(Refusal::State("it is assigned elsewhere")),
        }
    }

    fn difference(&self, address: &Address, provider: Provider) -> Difference {
        let place = Placement { interface: resolve_interface(self.place(), provider).ok().flatten().or(self.place().interface), ..*self.place() };
        let desired = match self {
            Self::Assign(_) | Self::Move { .. } => vec![place.requested(&address.assigned)],
            Self::Unassign(_) => Vec::new(),
        };
        let occupied = place.occupied(&address.assigned);
        match &address.replaces {
            Some(former) if occupied == desired => Difference::new("replaces", None::<&str>, former),
            Some(_) | None => Difference::new("assigned", desired, occupied),
        }
    }
}

impl Address {
    #[must_use]
    pub fn is_at(&self, provider: Provider, slot: Slot<'_>) -> bool {
        let is_within = |occupied: Option<&str>| slot.interface.is_none_or(|requested| occupied.is_some_and(|occupied| is_interface_prefix(provider, requested, occupied)));
        self.assigned.iter().any(|attachment| attachment.slot().is_on(provider, slot) && is_within(attachment.interface.as_deref()))
    }

    #[must_use]
    pub fn position(&self, provider: Provider, change: Move<'_>) -> Position { change.position(&self.assigned, |slot| self.is_at(provider, slot)) }
}

impl Resource for Address {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "address";
    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(address: &Observation<Self>, change: &Change<'_>, provider: Provider, capabilities: Capabilities) -> Comparison {
        let comparison = Comparison::of(change.status(&address.observed, provider, capabilities), change.difference(&address.observed, provider));
        Comparison { is_changing: address.is_pending(), ..comparison }
    }

    fn removal(address: &Observation<Self>) -> SyncStatus {
        match address.observed.assigned.as_slice() {
            [_, ..] => SyncStatus::Refused(Refusal::State("it is still assigned")),
            [] if address.is_pending() => SyncStatus::Progressing,
            [] => SyncStatus::OutOfSync,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_interface_prefix(provider: Provider, prefix: &str, interface: &str) -> bool {
    let mut parts = interface.split('/');
    prefix.split('/').all(|expected| parts.next().is_some_and(|part| is_same(provider, expected, part)))
}

fn is_same_interface(provider: Provider, former: &Placement<'_>, target: &Placement<'_>) -> bool {
    let [left, right] = [former, target].map(|place| resolve_interface(place, provider).ok().flatten());
    former.slot().is_on(provider, target.slot()) && left.xor(right).is_none() && left.zip(right).is_none_or(|(left, right)| is_same(provider, left, right))
}

fn resolve_interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<Option<&'input str>, Refusal> {
    match (place.interface, place.machine.observed.interfaces.as_slice()) {
        (None, []) => Ok(None),
        (None, [only]) => Ok(Some(&only.id)),
        (None, interfaces) if let Ok(primary) = interfaces.iter().filter(|interface| interface.primary).exactly_one() => Ok(Some(&primary.id)),
        (Some(requested), interfaces) if interfaces.iter().any(|interface| is_interface_prefix(provider, &interface.id, requested)) => Ok(Some(requested)),
        _ => Err(Refusal::Invalid("select one of the machine's network interfaces")),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn require_interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<&'input str, ProviderError> {
    resolve_interface(place, provider)
        .and_then(|interface| interface.ok_or(Refusal::Unsupported("it has no network interface")))
        .map_err(|refusal| provider.refuse(&place.machine.identity.id, refusal))
}
