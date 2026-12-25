use core::net::IpAddr;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::ProviderError;
use zirbana_accounts::{Observation, Provider, Refusal, Resource, Standing, is_same};

use crate::disks::{Attachment, Placement, settling};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub ip: Option<IpAddr>,
    pub assigned: Vec<Attachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AddressFamily {
    Ipv4,
    Ipv6,
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub family: AddressFamily,
    pub machine: Option<&'input Observation<Machine>>,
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

impl Address {
    #[must_use]
    pub const fn moves_directly(provider: Provider) -> bool { matches!(provider, Provider::Aws | Provider::Digitalocean) }

    #[must_use]
    pub fn is_at(&self, provider: Provider, machine: &str, interface: Option<&str>) -> bool {
        self.assigned.iter().any(|held| is_same(provider, &held.machine, machine) && interface.is_none_or(|wanted| held.interface.as_deref().is_some_and(|held| within(provider, wanted, held))))
    }
}

impl Resource for Address {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider) -> Standing {
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let interface = match interface(place, provider) {
            Ok(interface) => interface,
            Err(refusal) => return Standing::Refused(refusal),
        };
        let is_here = found.observed.is_at(provider, &place.machine.identity.id, interface);
        let standing = match (change, found.observed.assigned.as_slice()) {
            (Change::Assign(_) | Change::Move { .. }, _) if is_here => Standing::Settled,
            (Change::Assign(_) | Change::Move { .. }, []) => Standing::Differs,
            (Change::Move { from, .. }, [held]) if is_same(provider, &held.machine, from) =>
                if Self::moves_directly(provider) {
                    Standing::Differs
                } else {
                    Standing::Refused(Refusal::Unsupported("the provider moves an address only after it is unassigned"))
                },
            (Change::Unassign(_), []) => Standing::Settled,
            (Change::Unassign(_), [_]) if is_here => Standing::Differs,
            _ => Standing::Refused(Refusal::State("it is assigned elsewhere")),
        };
        settling(found, standing)
    }

    fn removal(found: &Observation<Self>) -> Standing {
        settling(found, if found.observed.assigned.is_empty() { Standing::Differs } else { Standing::Refused(Refusal::State("it is still assigned")) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn within(provider: Provider, interface: &str, held: &str) -> bool {
    is_same(provider, interface, held) || held.split_at_checked(interface.len()).is_some_and(|(start, rest)| is_same(provider, start, interface) && rest.starts_with('/'))
}

fn interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<Option<&'input str>, Refusal> {
    let interfaces = &place.machine.observed.interfaces;
    match place.interface {
        Some(requested) => interfaces.iter().any(|held| within(provider, &held.id, requested)).then_some(Some(requested)),
        None if interfaces.is_empty() => return Ok(None),
        None => interfaces.iter().filter(|held| held.primary || interfaces.len() == 1).exactly_one().ok().map(|held| Some(held.id.as_str())),
    }
    .ok_or(Refusal::Invalid("select one of the machine's network interfaces"))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn selected<'input>(place: &Placement<'input>, provider: Provider) -> Result<&'input str, ProviderError> {
    interface(place, provider).and_then(|held| held.ok_or(Refusal::Unsupported("it has no network interface"))).map_err(|refusal| provider.refuse(&place.machine.identity.id, refusal))
}
