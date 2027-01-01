use std::collections::BTreeMap;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use serde_json::json;
use zirbana::names::Name;
use zirbana::network::Mesh;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::{Location, Provider, Supplier};
use zirbana_dns::zones::Content;

use super::Unread;
use crate::errors::failure::report;
use crate::host::each;
use crate::network::ingress::dns;
use crate::operator::Operator;
use crate::plan::inventory::holdings::{Account, Holdings, Object, Surveying};
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[schemars(rename = "AccountInventory")]
#[display("Accounts visible to {backend}/{environment} at {observed_at}\n{holdings}")]
pub struct Inventory {
    pub backend: Name,
    pub environment: Name,
    #[schemars(with = "String")]
    pub observed_at: jiff::Timestamp,
    #[serde(flatten)]
    pub holdings: Holdings,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn account_objects(&self, undeclared: bool) -> Result<(Inventory, Option<DeploymentError>), DeploymentError> {
        let mut inventory = self.run.observing(async || Box::pin(self.survey_accounts()).await).await?;
        inventory.holdings.objects.retain(|object| !undeclared || object.address.is_none());
        let unresolved = (!inventory.holdings.unread.is_empty()).then_some(DeploymentError::unresolved("account inventory"));
        Ok((inventory, unresolved))
    }

    async fn survey_accounts(&self) -> Result<Inventory, DeploymentError> {
        fn key(object: &Object) -> impl Ord + '_ { (&object.account, &object.kind, &object.identity) }

        let (state, environment) = (self.state().await?, self.environment);
        let intent = state.intent(self)?;
        let accounts = &self.accounts;
        let holdings = Surveying { operator: self, state: &state, instances: &intent.resources.instances, all: true };
        let records = each(dns::declared(environment), self.run.parallel, async |(address, (zone, origin))| {
            let zone = accounts.zone_client(zone).await?;
            let scope = Account { provider: zone.managed()?.provider(), id: zone.zone().observed.account.clone(), location: zone.zone().location.clone(), parent: Some(zone.zone().identity.clone()) };
            let recorded = state.recorded_zone(&address, origin, Some(scope.provider));
            let zone_matches = recorded.as_ref().is_ok_and(|recorded| recorded.as_ref().is_none_or(|held| held.matches(scope.provider, scope.id.as_deref(), zone.zone())));
            let routes = intent.routes.iter().filter(|route| Address::from(route.zone.id()) == address);
            let left = state.names().filter(|(_, known)| Address::from(known.declared.id()) == address);
            let names = routes.map(|route| (&route.hostname, state.name(&route.hostname))).chain(left.map(|(host, known)| (host, Some(known))));
            let names = names.map(|(host, known)| (host.to_string(), (Address::from(Segment::Route(host.clone())), known))).collect::<BTreeMap<_, _>>();
            let parent = Account { parent: None, ..scope.clone() }.object(Kind::Zone, zone.zone(), zone_matches.then(|| address.clone()), None);
            let (rows, failure) = zone.records(None).await.map_or_else(|error| (Vec::new(), Some(DeploymentError::from(error).at(address))), |rows| (rows, None));
            let objects = rows.into_iter().flat_map(|found| {
                let key = &found.observed.key;
                let name = key.name.to_ascii();
                let route = names.get(name.trim_end_matches('.'));
                let claimed = zone_matches && route.and_then(|(_, known)| *known).is_some_and(|known| state.announces(known, &zone, &found));
                let route_address = route.map(|(address, _)| address.clone());
                let (owner, related) = if claimed { (route_address, None) } else { (None, route_address) };
                let record_error = match &found.observed.content {
                    Content::Unreadable { reason } => Some(DeploymentError::reported(FailureClass::Refused, format!("{key} under {}: {reason}", zone.zone().identity.id))),
                    _ => None,
                };
                let observed = found.map(|record| json!({ "key": record.key, "set": record.content.set(), "native": record.native, "supported": record.content.set().is_some() }));
                let object = scope.object("dns-record", &observed, owner, None).map(|object| Object { related, ..object }).map_err(DeploymentError::from);
                core::iter::once(object).chain(record_error.map(Err))
            });
            let failures = recorded.err().into_iter().chain(failure);
            Ok::<_, DeploymentError>(core::iter::once(parent.map_err(DeploymentError::from)).chain(objects).chain(failures.map(Err)).collect())
        });
        let controlled = self.mesh().and_then(|mesh| match mesh {
            Mesh::Tailscale(held) => Some((mesh, Provider::Tailscale, held.tailnet.to_string())),
            Mesh::Netbird(held) => Some((mesh, Provider::Netbird, held.endpoint.as_ref().origin().ascii_serialization())),
            Mesh::Wireguard(_) => None,
        });
        let peers = OptionFuture::from(controlled.map(async |(mesh, provider, id)| {
            let account = Account { provider, id: Some(id), location: Location::default(), .. };
            let members = state.joined_meshes().map(|(machine, mesh, _, joined)| (&joined.membership.member.identity, Address::from(StepKind::Membership(machine, &mesh)))).collect::<BTreeMap<_, _>>();
            let network = accounts.mesh(mesh).await?;
            let listed = stream::iter(network.peers()).flat_map(<dyn Supplier<_>>::discover);
            let objects = listed.map(|peer| {
                let peer = peer?;
                Ok(account.object("mesh-peer", &peer, members.get(&peer.identity).cloned(), None)?)
            });
            Ok::<_, DeploymentError>(objects.collect::<Vec<_>>().await)
        }));
        let ((Holdings { mut objects, mut unread }, errors), records, peers) = tokio::join!(holdings.read(|_| true), records, peers);
        let (others, failed): (Vec<_>, Vec<_>) = records.into_iter().chain(peers).flatten_ok().map(Result::flatten).partition_result();
        unread.extend(failed.iter().chain(&errors).flat_map(DeploymentError::causes).map(Unread::from));
        objects.extend(others);
        objects.sort_by(|left, right| (key(left), left.address.is_none()).cmp(&(key(right), right.address.is_none())));
        objects.dedup_by(|right, left| {
            let repeated = key(left) == key(right);
            if repeated && left.holder.is_none() {
                left.holder = right.holder.take();
            }
            repeated
        });
        Ok(Inventory { backend: self.document.backend.clone(), environment: self.name().clone(), observed_at: jiff::Timestamp::now(), holdings: Holdings { objects, unread } })
    }
}
