use futures::future::join;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(any(feature = "azure", feature = "google"))]
use zirbana_accounts::Progress;
use zirbana_accounts::{Provider, ProviderError};

use crate::networks::{Lookup, Network, Networks, is_same};
#[cfg(all(any(feature = "azure", feature = "google"), any(feature = "aws", feature = "digitalocean")))]
use crate::operations::foreign;
use crate::operations::{Operation, Outcome};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peering {
    pub identities: Vec<String>,
    pub state: PeeringState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PeeringState {
    PendingAcceptance,
    Provisioning,
    Active,
    Deleting,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Side<T> {
    networks: T,
    network: Network,
}

#[derive(Debug, Clone)]
pub struct Pair<T> {
    sides: [Side<T>; 2],
    name: String,
    recorded: Vec<String>,
}

impl<T> Pair<T> {
    fn new(provider: Provider, [left, right]: [Side<T>; 2]) -> Self {
        let mut ends = [left.network.id.as_str(), right.network.id.as_str()];
        ends.sort_unstable();
        let name = Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{provider}/{}", ends.join("/")).as_bytes());
        Self { sides: [left, right], name: format!("peer-{}", name.simple()), recorded: Vec::new() }
    }
}

macro_rules! dispatch {
    ($peerings:expr, $pair:ident => $operation:expr) => {
        match $peerings {
            #[cfg(feature = "aws")]
            Peerings::Aws($pair) => $operation,
            #[cfg(feature = "azure")]
            Peerings::Azure($pair) => $operation,
            #[cfg(feature = "digitalocean")]
            Peerings::Digitalocean($pair) => $operation,
            #[cfg(feature = "google")]
            Peerings::Google($pair) => $operation,
        }
    };
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Peerings {
    #[cfg(feature = "aws")]
    Aws(Pair<crate::networks::aws::Networks>),
    #[cfg(feature = "azure")]
    Azure(Box<Pair<crate::networks::azure::Networks>>),
    #[cfg(feature = "digitalocean")]
    Digitalocean(Pair<crate::networks::digitalocean::Networks>),
    #[cfg(feature = "google")]
    Google(Pair<crate::networks::google::Networks>),
}

impl Peerings {
    pub fn between(left: (&Networks, &Network), right: (&Networks, &Network)) -> Result<Self, ProviderError> {
        let ((source, first), (target, second)) = (left, right);
        let provider = source.provider();
        macro_rules! paired {
            ($variant:ident, $left:expr, $($other:literal),+) => {
                match target {
                    Networks::$variant(networks) => Some([Side { networks: $left.clone(), network: first.clone() }, Side { networks: networks.clone(), network: second.clone() }]),
                    #[cfg(any($(feature = $other),+))]
                    _ => None,
                }
                .filter(|_| !is_same(provider, &first.id, &second.id))
                .map(|sides| Self::$variant(Pair::new(provider, sides).into()))
            };
        }
        match source {
            #[cfg(feature = "aws")]
            Networks::Aws(networks) => paired!(Aws, networks, "azure", "digitalocean", "google"),
            #[cfg(feature = "azure")]
            Networks::Azure(networks) => paired!(Azure, networks, "aws", "digitalocean", "google"),
            #[cfg(feature = "digitalocean")]
            Networks::Digitalocean(networks) => paired!(Digitalocean, networks, "aws", "azure", "google"),
            #[cfg(feature = "google")]
            Networks::Google(networks) => paired!(Google, networks, "aws", "azure", "digitalocean"),
        }
        .ok_or_else(|| ProviderError::configuration(provider, &first.id, "a peering connects two distinct networks of one provider"))
    }

    #[must_use]
    pub fn with_recorded(mut self, peering: &Peering) -> Self {
        dispatch!(&mut self, pair => pair.recorded.clone_from(&peering.identities));
        self
    }

    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
        }
    }

    #[must_use]
    pub const fn repeats_creation(&self) -> bool { matches!(self.provider(), Provider::Azure | Provider::Google) }

    #[must_use]
    pub fn matches_recorded(&self, observed: &Peering) -> bool {
        let recorded = dispatch!(self, pair => &pair.recorded);
        recorded.len() == observed.identities.len() && recorded.iter().zip(&observed.identities).all(|(expected, actual)| is_same(self.provider(), expected, actual))
    }

    pub async fn read(&self) -> Result<Option<Peering>, ProviderError> { dispatch!(self, pair => pair.read().await) }

    pub async fn create(&self, request: Uuid) -> Result<Outcome<Peering>, ProviderError> {
        let [(left, first), (right, second)] = dispatch!(self, pair => {
            let [left, right] = &pair.sides;
            let (first, second) = join(left.networks.read(Lookup::Id(&left.network.id)), right.networks.read(Lookup::Id(&right.network.id))).await;
            [(&left.network, first?), (&right.network, second?)]
        });
        let is_unchanged = |expected: &Network, current: Option<Network>| {
            current.is_some_and(|current| {
                is_same(self.provider(), &current.id, &expected.id) && is_same(self.provider(), &current.identity, &expected.identity) && current.prefixes == expected.prefixes && current.ready
            })
        };
        (is_unchanged(left, first) && is_unchanged(right, second)).ok_or_else(|| self.refused("a peered network changed or is still being provisioned"))?;
        dispatch!(self, pair => pair.create(request).await)
    }

    pub async fn delete(&self, expected: &Peering, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.read().await? {
            Some(current) if current.identities.iter().all(|id| expected.identities.iter().any(|expected| is_same(self.provider(), expected, id))) => {
                dispatch!(self, pair => pair.delete(request).await)
            }
            Some(_) => Err(self.refused("the peering has another identity")),
            None => Ok(None),
        }
    }

    #[cfg(any(feature = "azure", feature = "google"))]
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match self {
            #[cfg(feature = "azure")]
            Self::Azure(pair) => pair.status(operation).await,
            #[cfg(feature = "google")]
            Self::Google(pair) => pair.status(operation).await,
            #[cfg(feature = "aws")]
            Self::Aws(_) => Err(foreign(Provider::Aws, operation)),
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Err(foreign(Provider::Digitalocean, operation)),
        }
    }

    fn refused(&self, reason: &'static str) -> ProviderError { ProviderError::configuration(self.provider(), dispatch!(self, pair => &pair.name), reason) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "google"))]
fn combined([left, right]: [Option<Peering>; 2]) -> Option<Peering> {
    let state = match (left.as_ref().map(|side| side.state), right.as_ref().map(|side| side.state)) {
        (None, None) => return None,
        (Some(PeeringState::Active), Some(PeeringState::Active)) => PeeringState::Active,
        (_, Some(PeeringState::Unknown)) | (Some(PeeringState::Unknown), _) => PeeringState::Unknown,
        (_, Some(PeeringState::Deleting)) | (Some(PeeringState::Deleting), _) => PeeringState::Deleting,
        _ => PeeringState::Provisioning,
    };
    Some(Peering { identities: left.into_iter().chain(right).flat_map(|side| side.identities).collect(), state })
}

#[cfg(any(feature = "azure", feature = "google"))]
fn settled(sides: &[Option<Peering>; 2]) -> Option<Peering> {
    combined(sides.clone()).filter(|peering| sides.iter().all(Option::is_some) || matches!(peering.state, PeeringState::Active | PeeringState::Deleting | PeeringState::Unknown))
}
