use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_placement::catalog::interface;
use zirbana_placement::services::ShareKind;
use zirbana_reverse_proxy::traefik::startup::Tls;

use super::hosts::{ServiceRequest, Services};
use super::postgres::ServerRequest;
use super::postgres::queues::exchange::MessageExchange;
use super::traefik::{self, Front, Overwrites};
use super::{Reconciled, ServiceTarget, Settled, conclude, object_storage};
use crate::DeploymentError;
use crate::operator::Claimed;
use crate::state::record::Engine;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<S> Claimed<'_, Services<'_, S>> {
    pub(crate) async fn create(&self, exchange: &MessageExchange, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let state = self.claim.with_current_writers().await?;
        let writes = |name: &Name| state.writer(name).is_ok_and(|server| server.machine == self.machine);
        let named = self.requests.iter().map(|service| service.source).filter(|source| source.shares.iter().any(|share| owners.contains(&share.owner)));
        let unsettled = Mutex::new(Vec::new());
        let settled = |owner: &Address, result: Result<(), DeploymentError>| unsettled.lock().extend(result.err().map(|error| error.at(owner.clone())));
        let creating = named.filter(|source| writes(source.name())).map(async |source| Box::pin(self.contents(source.name(), exchange, false, Some(&settled))).await.err());
        let failed = join_all(creating).await;
        DeploymentError::all(failed.into_iter().flatten().chain(unsettled.into_inner()))
    }

    pub(crate) async fn contents(
        &self,
        name: &Name,
        exchange: &MessageExchange,
        retires: bool,
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let service = self.requests.iter().find(|service| service.source.name() == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        let filling = Box::pin(self.fill(service, exchange, retires, settled));
        let Some(proxy) = self.requests.iter().find(|service| service.is_proxy()).filter(|_| interface(service.source.category).is_proxied) else {
            return filling.await?.complete();
        };
        let state = self.state();
        let proxy = ServiceTarget { docker: self.docker, stored: state.services.member(proxy.source.name(), self.on())? };
        let users = service.shares.iter().filter_map(|request| if let ShareKind::Bucket(policy) = &request.share.kind { Some((request.share.object(), [(request, policy.lock)])) } else { None });
        let selected = grouped::<_, _, Vec<_>>(users).into_iter().filter(|(_, users)| users.iter().any(|(request, _)| request.is_selected));
        let (locked, open): (BTreeMap<_, _>, BTreeMap<_, _>) = selected.partition(|(_, users)| {
            let owner = users.iter().find(|(request, _)| !request.share.is_read());
            owner.map_or_else(|| users.iter().any(|(_, is_locked)| *is_locked), |(_, is_locked)| *is_locked)
        });
        traefik::lock(proxy, name, locked.keys().copied()).await?;
        if retires {
            let (buckets, fronts) = (iter::chain(locked.keys(), open.keys()).copied().collect(), self.requests.iter().map(|service| AsRef::<str>::as_ref(service.source.name())).collect());
            traefik::retire(proxy, name, &buckets, &fronts, &state.publications.values().map(|publication| publication.file.as_str()).collect()).await?;
        }
        let filled = filling.await?.complete()?;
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
        retires: bool,
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let (state, name) = (self.state(), service.source.name());
        let target = ServiceTarget { docker: self.docker, stored: state.services.member(name, self.on())? };
        let filling = async {
            if let Engine::Postgres(_) = &target.stored.ownership()?.engine {
                let wanted = ServerRequest::new(*target.stored, &state, exchange, service.shares.iter().filter_map(|request| request.database(&state)));
                let (claimed, server) = (Claimed::new(self.context, self.claim), target.postgres()?);
                return Box::pin(claimed.reconcile_databases(&server, &wanted, retires, async |_: &BTreeMap<&str, u64>| Ok(BTreeMap::new()), async |_, _| Ok(()), settled.as_ref())).await;
            }
            let leaving = if retires { target.leaving(&service.shares) } else { BTreeSet::new() };
            let Settled { locked, refused } = target.settle(&service.shares, &state, leaving).await?;
            let owners = service.shares.iter().filter(|request| request.is_selected).map(|request| (request.share.native_name.as_str(), &request.share.owner)).into_group_map();
            let concluded = refused.into_iter().map(|(name, failure)| {
                let owners = owners.get(name).into_iter().flatten().copied();
                (owners.clone().cloned().collect::<Vec<_>>(), conclude(owners, name, settled.as_ref(), Err(failure)).err())
            });
            let (refused, failures): (Vec<_>, Vec<_>) = concluded.unzip();
            Ok(Reconciled { refused: refused.into_iter().flatten().collect(), locked, failures: failures.into_iter().flatten().collect(), .. })
        };
        Ok(DeploymentError::contained(filling.await)?.unwrap_or_else(|error| Reconciled { failures: vec![error], .. }))
    }

    pub(crate) async fn end_former_logins(&self, name: &Name) -> Result<(), DeploymentError> {
        let state = self.state();
        let ended = state.unheld_logins(name);
        if ended.is_empty() {
            return Ok(());
        }
        let target = ServiceTarget { docker: self.docker, stored: state.services.member(name, self.on())? };
        for client in &ended {
            self.claim.admit().await?;
            client.end_former(self.context, &state, target).await?;
        }
        Ok(self.claim.end_former_logins(name, &ended).await?)
    }
}
