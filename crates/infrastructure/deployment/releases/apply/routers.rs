use core::num::NonZero;
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::published_ports;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::roles::PoolerChanges;

use super::Deploying;
use super::hosts::Runtime;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership::ServiceRole;
use crate::machines::bootstrap::Destination;
use crate::services::routers::entrances::{Entrances, Site, lead, place};
use crate::services::routers::{self, dismiss};
use crate::services::{ServiceTarget, postgres};
use crate::state::record::Location;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    // --- [PLACEMENT]

    pub(super) async fn place_poolers(&self, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let consumers = self.connectivity_with(&self.claim.state(), |_| None).consumers(instance);
        let ready = consumers.iter().filter_map(|on| Some((on, self.host(on.name()).ok()?.ready().ok()?)));
        let placing = ready.map(async |(on, runtime)| place(self.claim, instance.name(), (on, &runtime.connection), &published_ports(&runtime.observed.containers)).await);
        DeploymentError::all(join_all(placing).await.into_iter().filter_map(Result::err))
    }

    pub(super) async fn end_poolers(&self) -> Result<(), DeploymentError> {
        let (state, project) = (self.claim.state(), &self.operator.project);
        let connectivity = self.connectivity_with(&state, |_| None);
        let left = state.services.instances.iter().flat_map(|(name, held)| {
            let instance = self.placement.resources.instances.iter().find(|instance| *instance.name() == name.0).filter(|instance| state.is_routed(instance));
            let consumers = instance.map_or_default(|instance| connectivity.consumers(instance));
            held.poolers.keys().filter_map(Location::machine).filter(move |on| !consumers.contains(*on)).map(move |on| (&name.0, on))
        });
        let ending = left.map(async |(name, on)| {
            match self.host(on.name()).and_then(|host| host.ready()) {
                Ok(runtime) => {
                    dismiss(runtime.connection.clone().into(), project, name).await?;
                    runtime.remove(project, &ServiceRole::Router.container_name(project, name), self.bound).await?;
                }
                Err(_) if self.named.machines.iter().any(|machine| machine.id == *on) => return Ok(()),
                Err(_) => {}
            }
            let forgetting = self.claim.update(|next| {
                next.services.instances.get_mut(name).into_iter().for_each(|held| _ = held.poolers.remove(&Location::from(Some(on))));
                Ok::<_, DeploymentError>(())
            });
            forgetting.await
        });
        DeploymentError::all(join_all(ending).await.into_iter().filter_map(Result::err))
    }

    // --- [ROUTES]

    pub(super) async fn route_connections(&self, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let (state, name, project) = (self.claim.with_current_writers().await?, instance.name(), &self.operator.project);
        let stored = state.writer(name)?;
        let on = stored.machine.ok_or_else(|| refused(&instance.address(), "has no machine"))?;
        let target = ServiceTarget { docker: &self.host(on.name())?.ready()?.docker, project, stored, bound: self.bound };
        let exchange = self.exchange([name]).await;
        let (limits, logins) = postgres::pooled(target, &instance.shares, (&state, exchange.server(name))).await?;
        let connectivity = self.connectivity_with(&state, |_| None);
        let entrances = Entrances { operator: &self.operator, claim: self.claim, connectivity: &connectivity, instance, limits, logins };
        let placed = stored.instance.poolers.iter().filter_map(|(location, pooler)| Some((location.machine()?, pooler)));
        let opening = placed.map(async |(on, pooler)| {
            let prepared = self.hosts.get(on.name()).and_then(|host| host.runtime.get()).and_then(|runtime| Some((runtime, runtime.installed.as_ref()?)));
            let Some((Runtime { connection, docker, .. }, (Destination { home, .. }, version))) = prepared else {
                return OptionFuture::from(pooler.is_ready.then(|| self.refresh(&entrances, (on, pooler.port)))).await.unwrap_or(Ok(()));
            };
            entrances.open((on, pooler.port), &Site { connection: connection.clone(), docker: docker.clone(), home: home.clone(), version: version.clone() }).await
        });
        DeploymentError::all(join_all(opening).await.into_iter().filter_map(Result::err))
    }

    async fn refresh(&self, entrances: &Entrances<'_>, (on, port): (&Id<{ Kind::Machine }>, NonZero<u16>)) -> Result<(), DeploymentError> {
        let opening = async { entrances.open((on, port), &Site::reach(&self.operator, self.claim, entrances.connectivity.state, on).await?).await };
        let Err(error) = opening.await else { return Ok(()) };
        tracing::warn!(machine = %on, server = %entrances.instance.address(), error = %Report::new(error), "could not tell its PgBouncer the present logins, so the next copy that starts there does");
        entrances.record(on, false).await
    }

    pub(super) async fn lead_from(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) {
        let state = self.claim.state();
        let is_used = state.is_routed(instance) && self.connectivity_with(&state, |_| None).consumers(instance).contains(on);
        let leading = OptionFuture::from(is_used.then(|| Box::pin(lead(self.run, (&self.operator, self.claim), self, (instance, on))))).await;
        if let Some(Err(error)) = leading {
            tracing::warn!(machine = %on, server = %instance.address(), error = %Report::new(error), "could not start its PgBouncer there, so the next copy that starts there does");
        }
    }

    pub(super) async fn follow(&self, instance: &Instance<Hosting>, changes: PoolerChanges) -> Result<(), DeploymentError> {
        if changes.databases.is_empty() && changes.logins.is_empty() {
            return Ok(());
        }
        let state = self.claim.with_current_writers().await?;
        let stored = state.writer(instance.name())?;
        let on = stored.machine.ok_or_else(|| refused(&instance.address(), "has no machine"))?;
        let target = ServiceTarget { docker: &self.host(on.name())?.ready()?.docker, project: &self.operator.project, stored, bound: self.bound };
        let server = target.postgres()?;
        routers::follow(&self.operator, (&state, *stored), &server, changes).await
    }
}
