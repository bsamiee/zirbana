use std::error::Report;

use futures::future::{OptionFuture, join_all};
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::published_ports;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::roles::PoolerChanges;

use super::Deploying;
use super::hosts::Runtime;
use crate::DeploymentError;
use crate::application::Platform;
use crate::errors::refused;
use crate::host::ownership::ServiceRole;
use crate::machines::bootstrap::Destination;
use crate::machines::daemons::UnitName;
use crate::services::ServiceTarget;
use crate::services::postgres::ServerRequest;
use crate::services::routers::entrances::{Entrances, Site};
use crate::state::Snapshot;
use crate::state::record::Location;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    fn writer<'state>(&'state self, state: &'state Snapshot, instance: &Instance<Hosting>) -> Result<ServiceTarget<'state>, DeploymentError> {
        let stored = state.writer(instance.name())?;
        let on = stored.machine.ok_or_else(|| refused(&instance.address(), "has no machine"))?;
        Ok(ServiceTarget { docker: &self.host(on.name())?.ready()?.docker, stored })
    }

    // --- [PLACEMENT]

    pub(super) async fn place_poolers(&self, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let consumers = self.connectivity(&self.claimed.state()).consumers(instance);
        let ready = consumers.iter().filter_map(|on| Some((on, self.hosts.get(on.name())?.runtime.get()?)));
        let placing = ready.map(async |(on, runtime)| self.claimed.place_pooler(instance.name(), on, &runtime.connection, &published_ports(&runtime.observed.containers)).await);
        DeploymentError::all(join_all(placing).await.into_iter().filter_map(Result::err))
    }

    pub(super) async fn end_poolers(&self) -> Result<(), DeploymentError> {
        let (state, project) = (self.claimed.state(), &self.claimed.project);
        let connectivity = self.connectivity(&state);
        let left = state.services.instances.iter().flat_map(|(name, held)| {
            let instance = self.placement.instance(&held.address(name)).filter(|instance| state.is_routed(instance));
            let consumers = instance.map_or_default(|instance| connectivity.consumers(instance));
            held.poolers.keys().filter_map(Location::machine).filter(move |on| !consumers.contains(*on)).map(move |on| (&name.0, on))
        });
        let ending = left.map(async |(name, on)| {
            match self.hosts.get(on.name()).map(|host| host.runtime.get()) {
                Some(Some(runtime)) => {
                    UnitName::Router(name.to_string()).dismiss(runtime.connection.clone().into(), project).await?;
                    runtime.remove(&ServiceRole::Router.container_name(project, name)).await?;
                }
                Some(None) => return Ok(()),
                None => {}
            }
            let forgetting = self.claimed.claim.update(|next| {
                next.services.instances.get_mut(name).into_iter().for_each(|held| _ = held.poolers.remove(&Location::from(Some(on))));
                Ok::<_, DeploymentError>(())
            });
            forgetting.await
        });
        DeploymentError::all(join_all(ending).await.into_iter().filter_map(Result::err))
    }

    // --- [ROUTES]

    pub(super) async fn route_connections(&self, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let state = self.claimed.claim.with_current_writers().await?;
        let (target, exchange) = (self.writer(&state, instance)?, self.exchange([instance.name()]).await);
        let (limits, logins) = ServerRequest::retaining(*target.stored, &state, &exchange, &instance.shares).pooled(&*target.postgres()?).await?;
        let connectivity = self.connectivity(&state);
        let entrances = Entrances { claimed: self.claimed, connectivity: &connectivity, instance, limits, logins };
        let placed = target.stored.instance.poolers.iter().filter_map(|(location, pooler)| Some((location.machine()?, pooler)));
        let opening = placed.map(async |(on, pooler)| {
            let prepared = self.hosts.get(on.name()).and_then(|host| host.runtime.get()).and_then(|runtime| Some((runtime, runtime.installed.as_ref()?)));
            let Some((Runtime { connection, docker, .. }, (Destination { home, .. }, version))) = prepared else {
                let refreshing = async { entrances.open(on, pooler.port, &Site::reach(&self.claimed, &state, on).await?).await };
                let Some(Err(error)) = OptionFuture::from(pooler.is_ready.then(|| Box::pin(refreshing))).await else { return Ok(()) };
                tracing::warn!(machine = %on, server = %instance.address(), error = %Report::new(error), "could not tell its PgBouncer the present logins, so the next copy that starts there does");
                return entrances.record(on, false).await;
            };
            entrances.open(on, pooler.port, &Site { connection: connection.clone(), docker: docker.clone(), home: home.clone(), version: version.clone() }).await
        });
        DeploymentError::all(join_all(opening).await.into_iter().filter_map(Result::err))
    }

    pub(super) async fn lead_from(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) {
        let state = self.claimed.state();
        let is_used = state.is_routed(instance) && self.connectivity(&state).consumers(instance).contains(on);
        let leading = OptionFuture::from(is_used.then(|| Box::pin(self.claimed.open_pooler(self, instance, on)))).await;
        if let Some(Err(error)) = leading {
            tracing::warn!(machine = %on, server = %instance.address(), error = %Report::new(error), "could not start its PgBouncer there, so the next copy that starts there does");
        }
    }

    pub(super) async fn follow(&self, instance: &Instance<Hosting>, changes: PoolerChanges) -> Result<(), DeploymentError> {
        if changes.databases.is_empty() && changes.logins.is_empty() {
            return Ok(());
        }
        let state = self.claimed.claim.with_current_writers().await?;
        let target = self.writer(&state, instance)?;
        self.claimed.follow_routers(&state, *target.stored, &*target.postgres()?, changes).await
    }
}
