use core::net::IpAddr;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "azure", feature = "google"))]
use tokio::time::sleep;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::ProviderError;
#[cfg(any(feature = "azure", feature = "google"))]
use zirbana_accounts::{Looks, Operation, Progress, Scope};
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
        let is_at = |interface| found.observed.is_at(provider, &place.machine.identity.id, interface);
        let standing = match (change, found.observed.assigned.as_slice(), interface(place, provider)) {
            (Change::Unassign(_), ..) if !is_at(None) => Standing::Settled,
            (_, _, Err(refusal)) => Standing::Refused(refusal),
            (Change::Unassign(_), _, Ok(interface)) if is_at(interface) => Standing::Differs,
            (Change::Unassign(_), ..) => Standing::Refused(Refusal::State("it is assigned at another interface")),
            (_, _, Ok(interface)) if is_at(interface) => Standing::Settled,
            (_, [], _) => Standing::Differs,
            (Change::Move { from, .. }, [held], _) if is_same(provider, &held.machine, from) =>
                if Self::moves_directly(provider) {
                    Standing::Differs
                } else {
                    Standing::Refused(Refusal::Unsupported("the provider moves an address only after it is unassigned"))
                },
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
    let mut parts = held.split('/');
    interface.split('/').all(|wanted| parts.next().is_some_and(|part| is_same(provider, wanted, part)))
}

fn interface<'input>(place: &Placement<'input>, provider: Provider) -> Result<Option<&'input str>, Refusal> {
    match (place.interface, place.machine.observed.interfaces.as_slice()) {
        (None, []) => Ok(None),
        (None, [only]) => Ok(Some(&only.id)),
        (None, several) if let Ok(primary) = several.iter().filter(|held| held.primary).exactly_one() => Ok(Some(&primary.id)),
        (Some(requested), held) if held.iter().any(|held| within(provider, &held.id, requested)) => Ok(Some(requested)),
        _ => Err(Refusal::Invalid("select one of the machine's network interfaces")),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn selected<'input>(place: &Placement<'input>, provider: Provider) -> Result<&'input str, ProviderError> {
    interface(place, provider).and_then(|held| held.ok_or(Refusal::Unsupported("it has no network interface"))).map_err(|refusal| provider.refuse(&place.machine.identity.id, refusal))
}

#[cfg(any(feature = "azure", feature = "google"))]
async fn finished(account: &dyn Scope, operation: &Operation, action: &'static str) -> Result<(), ProviderError> {
    let mut looks = Looks::default();
    loop {
        match account.status(operation).await.map_err(ProviderError::unconfirmed)? {
            Progress::Pending { after } => sleep(looks.after(after)).await,
            Progress::Failed { reason } => break Err(ProviderError::sdk(account.provider(), action)(reason)),
            Progress::Finished | Progress::Expired | Progress::Awaiting(_) => break Ok(()),
        }
    }
}
