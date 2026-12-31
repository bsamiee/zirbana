use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_postgres::databases::Retirement;
use zirbana_reverse_proxy::traefik::startup::Tls;

use super::hosts::{ServiceRequest, Services, Site};
use super::postgres::queues::exchange::MessageExchange;
use super::traefik::{self, Front, Overwrites};
use super::{Administration, Reconciled, ServiceTarget, Settled, conclude, object_storage};
use crate::DeploymentError;
use crate::operator::Claimed;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<S: Site> Claimed<'_, Services<'_, S>> {
    pub(crate) async fn create(&self, exchange: &MessageExchange, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let state = self.claim.with_current_writers().await?;
        let named = self.requests.iter().map(|service| service.source).filter(|source| state.writes_on(source.name(), self.on()) && source.shares.iter().any(|share| owners.contains(&share.owner)));
        let unsettled = Mutex::new(Vec::new());
        let settled = |owner: &Address, result: Result<(), DeploymentError>| unsettled.lock().extend(result.err().map(|error| error.at(owner.clone())));
        let creating = named.map(async |source| Box::pin(self.contents(source.name(), exchange, Retirement::Deferred, Some(&settled))).await.err());
        let failed = join_all(creating).await;
        DeploymentError::all(failed.into_iter().flatten().chain(unsettled.into_inner()))
    }

    pub(crate) async fn contents(
        &self,
        name: &Name,
        exchange: &MessageExchange,
        retirement: Retirement,
        settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let service = self.requests.iter().find(|service| service.source.name() == name).ok_or_else(|| DeploymentError::unplanned(name))?;
        service.server()?;
        let filling = Box::pin(self.fill(service, exchange, retirement, settled));
        let Some(proxy) = self.requests.iter().find(|service| service.is_proxy()).filter(|_| interface(service.source.category).is_proxied) else {
            return filling.await;
        };
        let state = self.state();
        let proxy = ServiceTarget { docker: self.docker, stored: state.services.member(proxy.source.name(), self.on())? };
        let users = service.shares.iter().filter_map(|request| Some((request.share.object(), [(request, request.share.kind.try_as_bucket_ref()?.lock)])));
        let selected = grouped::<_, _, Vec<_>>(users).into_iter().filter(|(_, users)| users.iter().any(|(request, _)| request.is_selected));
        let (locked, open): (BTreeMap<_, _>, BTreeMap<_, _>) = selected.partition(|(_, users)| {
            let owner = users.iter().find(|(request, _)| !request.share.is_read());
            owner.map_or_else(|| users.iter().any(|(_, is_locked)| *is_locked), |(_, is_locked)| *is_locked)
        });
        traefik::lock(proxy, name, locked.keys().copied()).await?;
        if retirement == Retirement::Due {
            let (buckets, fronts) = (iter::chain(locked.keys(), open.keys()).copied().collect(), self.requests.iter().map(|service| AsRef::<str>::as_ref(service.source.name())).collect());
            traefik::retire(proxy, name, &buckets, &fronts, &state.publications.values().map(|publication| publication.file.as_str()).collect()).await?;
        }
        let filled = filling.await?;
        let tls = if proxy.stored.member.has_certificate { Tls::Optional } else { Tls::Disabled };
        let front = Front { tls, ..object_storage::front(state.services.member(name, self.on())?, Overwrites::Refused)? };
        let unlocked = open.iter().filter(|(bucket, users)| !filled.locked.contains(**bucket) && users.iter().all(|(request, _)| !filled.refused.contains(&request.share.owner)));
        traefik::unlock(proxy, front, unlocked.map(|(bucket, _)| *bucket)).await?;
        Ok(filled)
    }

    async fn fill(
        &self,
        service: &ServiceRequest<'_>,
        exchange: &MessageExchange,
        retirement: Retirement,
        settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        if service.source.hosting == ServiceEngine::Postgres {
            let lead = async |server: &Administration<'_>, limits| self.site.open_poolers(self, service.source, server, limits).await;
            return Claimed::new(self.context, self.claim).settle_server(service.source, &service.shares, exchange, retirement, settled, lead).await;
        }
        let state = self.state();
        let target = ServiceTarget { docker: self.docker, stored: state.services.member(service.source.name(), self.on())? };
        let leaving = if retirement == Retirement::Due { target.leaving(&service.shares) } else { BTreeSet::new() };
        let Settled { locked, refused, failures } = target.settle(&service.shares, &state, leaving.clone(), &[]).await?;
        let owners = service.shares.iter().filter(|request| request.is_selected).map(|request| (request.share.native_name.as_str(), &request.share.owner)).into_group_map();
        let own = refused.into_iter().filter(|(name, _)| owners.contains_key(name.as_str()) || leaving.contains(name.as_str()));
        let concluded = own.map(|(name, failure)| {
            let owners = owners.get(name.as_str()).into_iter().flatten().copied();
            (owners.clone().cloned().collect::<Vec<_>>(), conclude(owners, &name, settled, Err(failure)).err())
        });
        let (refused, untold): (Vec<_>, Vec<_>) = concluded.unzip();
        Reconciled { refused: refused.into_iter().flatten().collect(), locked, failures: failures.into_iter().chain(untold.into_iter().flatten()).collect(), .. }.complete()
    }
}
