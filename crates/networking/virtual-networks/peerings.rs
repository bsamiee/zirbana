#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use core::any::Any;
use core::fmt::Debug;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, ProviderError};

use crate::networks::{Lookup, Network, Networks, Outcome};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeeringLink {
    pub identity: String,
    pub state: PeeringState,
    pub owned: bool,
}

#[derive(Debug, Clone)]
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
pub(crate) struct Pair<T> {
    pub sides: [(T, Network); 2],
    pub name: String,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
impl<T> Pair<T>
where
    T: Clone + 'static,
    Self: PeeringProvider + 'static,
{
    pub(crate) fn of(name: &str, (source, local): (&T, &Network), (target, remote): (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> {
        let sides = [(source.clone(), local.clone()), (target.downcast_ref::<T>()?.clone(), remote.clone())];
        Some(Arc::new(Self { sides, name: name.to_owned() }))
    }
}

#[cfg(any(feature = "azure", feature = "google"))]
impl<T> Pair<T> {
    pub(crate) const fn direction(&self, side: usize) -> (&(T, Network), &Network) {
        let [left, right] = &self.sides;
        if side == 0 { (left, &right.1) } else { (right, &left.1) }
    }
}

#[async_trait(?Send)]
pub trait PeeringProvider: Debug + Send + Sync {
    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError>;

    async fn connect(&self, side: usize, pending: Option<&PeeringLink>, request: Uuid) -> Result<Outcome<PeeringLink>, ProviderError>;

    async fn disconnect(&self, side: usize, link: &PeeringLink, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Peerings {
    pair: Arc<dyn PeeringProvider>,
    sides: [(Networks, Network); 2],
    name: String,
    recorded: Vec<String>,
}

impl Peerings {
    pub fn between((source, local): (&Networks, &Network), (target, remote): (&Networks, &Network)) -> Result<Self, ProviderError> {
        let mut ends = [local.id.as_str(), remote.id.as_str()];
        ends.sort_unstable();
        let name = format!("peer-{}", Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{}/{}", source.provider(), ends.join("/")).as_bytes()).simple());
        let pair = (source.provider() == target.provider() && local.id != remote.id).then(|| source.0.peering(&name, local, (&*target.0, remote))).flatten();
        let pair = pair.ok_or_else(|| ProviderError::configuration(source.provider(), &local.id, "a peering connects two distinct networks of one provider"))?;
        Ok(Self { pair, sides: [(source.clone(), local.clone()), (target.clone(), remote.clone())], name, recorded: Vec::new() })
    }

    #[must_use]
    pub fn with_recorded(self, peering: &Peering) -> Self { Self { recorded: peering.identities.clone(), ..self } }

    #[must_use]
    pub fn matches_recorded(&self, observed: &Peering) -> bool { self.recorded.len() == observed.identities.len() && self.recorded.iter().all(|id| observed.identities.contains(id)) }

    pub async fn read(&self) -> Result<Option<Peering>, ProviderError> { self.links().await.map(|links| combined(&links, &self.recorded)) }

    pub async fn create(&self, request: Uuid) -> Result<Outcome<Peering>, ProviderError> {
        let [(source, local), (target, remote)] = &self.sides;
        let (first, second) = join(source.read(Lookup::Id(&local.id)), target.read(Lookup::Id(&remote.id))).await;
        let is_unchanged = |expected: &Network, current: Option<Network>| current.is_some_and(|current| current.ready && current.is_same(expected));
        (is_unchanged(local, first?) && is_unchanged(remote, second?)).ok_or_else(|| self.refused("a peered network changed or is still being provisioned"))?;
        let mut links = self.links().await?;
        let side = match links.iter().position(|link| link.as_ref().is_none_or(|link| link.state == PeeringState::PendingAcceptance)) {
            Some(side) if links.iter().flatten().all(|link| !matches!(link.state, PeeringState::Deleting | PeeringState::Unknown)) => side,
            _ => return combined(&links, &self.recorded).map(Outcome::Ready).ok_or_else(|| ProviderError::incomplete(source.provider(), &self.name)),
        };
        match self.pair.connect(side, links.get(side).and_then(Option::as_ref), request).await? {
            Outcome::Pending { resource, operation } => Ok(Outcome::Pending { resource, operation: self.of_side(side, &operation) }),
            Outcome::Ready(link) => {
                links.splice(side..=side, [Some(link)]);
                combined(&links, &self.recorded).map(Outcome::Ready).ok_or_else(|| ProviderError::incomplete(source.provider(), &self.name).unconfirmed())
            }
        }
    }

    pub async fn delete(&self, expected: &Peering, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let links = self.links().await?;
        links.iter().flatten().all(|link| expected.identities.contains(&link.identity)).ok_or_else(|| self.refused("the peering has another identity"))?;
        for (side, link) in links.iter().enumerate() {
            let Some(link) = link.as_ref().filter(|link| link.state != PeeringState::Deleting) else { continue };
            if let Some(operation) = self.pair.disconnect(side, link, request).await? {
                return Ok(Some(self.of_side(side, &operation)));
            }
        }
        Ok(None)
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let (pair, side, held) = operation.receipt::<(String, String, Operation)>(self.sides[0].0.provider())?;
        let endpoint = self.sides.iter().find(|(_, network)| network.id == side).filter(|_| self.name == pair);
        let (networks, _) = endpoint.ok_or_else(|| self.refused("the operation belongs to another peering"))?;
        networks.status(&held).await
    }

    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError> {
        let links = self.pair.links().await?;
        (1..=self.sides.len()).contains(&links.len()).ok_or_else(|| ProviderError::incomplete(self.sides[0].0.provider(), &self.name))?;
        links.iter().flatten().all(|link| link.owned || self.recorded.contains(&link.identity)).then_some(links).ok_or_else(|| self.refused("the connection between these networks has another owner"))
    }

    fn of_side(&self, side: usize, operation: &Operation) -> Operation {
        let [left, right] = &self.sides;
        let network = if side == 0 { &left.1 } else { &right.1 };
        Operation::new(left.0.provider(), json!((&self.name, &network.id, operation)))
    }

    fn refused(&self, reason: &'static str) -> ProviderError { ProviderError::configuration(self.sides[0].0.provider(), &self.name, reason) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn combined(links: &[Option<PeeringLink>], recorded: &[String]) -> Option<Peering> {
    let present = links.iter().flatten().collect::<Vec<_>>();
    let has = |state| present.iter().any(|link| link.state == state);
    let state = match present.as_slice() {
        [] => return None,
        _ if has(PeeringState::Unknown) => PeeringState::Unknown,
        _ if has(PeeringState::Deleting) => PeeringState::Deleting,
        _ if has(PeeringState::PendingAcceptance) => PeeringState::PendingAcceptance,
        present if present.len() == links.len() && present.iter().all(|link| link.state == PeeringState::Active) => PeeringState::Active,
        _ => PeeringState::Provisioning,
    };
    let mut identities = present.into_iter().map(|link| link.identity.clone()).collect::<Vec<_>>();
    let priority = |id: &String| recorded.iter().position(|recorded| recorded == id).unwrap_or(recorded.len());
    identities.sort_unstable_by(|left, right| priority(left).cmp(&priority(right)).then_with(|| left.cmp(right)));
    Some(Peering { identities, state })
}
