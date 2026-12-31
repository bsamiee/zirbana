use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::published_ports;
use zirbana_firewall::Change;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::pgbouncer::PoolerLimits;

use super::Deploying;
use super::hosts::Runtime;
use crate::DeploymentError;
use crate::application::Platform;
use crate::host::ownership::{Component, ServiceRole};
use crate::machines::daemons::UnitName;
use crate::machines::hosts::Facts;
use crate::services::Administration;
use crate::services::poolers::entrances::{Entrances, Site};
use crate::state::record::Location;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    // --- [PLACEMENT]

    pub(super) async fn place_poolers(&self, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let used = self.connectivity(&self.claimed.state()).poolers(instance);
        if used.is_empty() {
            return Ok(());
        }
        let ready = used.iter().filter_map(|on| Some((on, self.hosts.get(on.name())?.runtime.get()?)));
        let placing = ready.map(async |(on, runtime)| self.claimed.place_pooler(instance.name(), on, &runtime.connection, &published_ports(&runtime.observed.containers)).await.map(drop));
        DeploymentError::settled::<_, ()>(placing).await?;
        let serving = instance.hosting.machines().filter_map(|on| self.hosts.get(on.name())).filter(|host| host.runtime.initialized());
        self.rule_hosts(Change::Open, serving).await
    }

    pub(super) async fn end_poolers(&self) -> Result<(), DeploymentError> {
        let (state, project) = (self.claimed.state(), &self.claimed.project);
        let connectivity = self.connectivity(&state);
        let recorded = state.services.instances.iter().flat_map(|(name, held)| held.poolers.keys().filter_map(Location::machine).map(move |on| (name.0.clone(), on)));
        let observed = self.hosts.values().filter_map(|host| Some((&host.machine.id, host.runtime.get()?))).flat_map(|(on, runtime)| {
            let services = runtime.observed.listed.iter().filter_map(|held| Component::read(held.labels.as_ref()));
            services.filter_map(move |component| if let Component::Service { instance, role: ServiceRole::Pooler } = component { Some((instance, on)) } else { None })
        });
        let is_used = |(name, on): &(Name, &Id<{ Kind::Machine }>)| match self.placement.instance(&state.services.address(name)) {
            Some(instance) => connectivity.poolers(instance).contains(*on),
            None => state.services.instances.contains_key(name) && state.leases_on(name).next().is_some(),
        };
        let ending = recorded.chain(observed).unique().filter(|pooler| !is_used(pooler)).map(async |(name, on)| {
            match self.hosts.get(on.name()).map(|host| host.runtime.get()) {
                Some(Some(runtime)) => {
                    UnitName::Router(name.to_string()).dismiss(runtime.connection.clone().into(), project).await?;
                    runtime.recovery.remove_owned([ServiceRole::Pooler.container_name(project, &name).as_str()]).await?;
                }
                Some(None) => return Ok(()),
                None => {}
            }
            Ok(self.claimed.claim.update(|next| next.services.instances.get_mut(&name).into_iter().for_each(|held| drop(held.poolers.remove(&Location::from(Some(on)))))).await?)
        });
        DeploymentError::settled(ending).await
    }

    // --- [ROUTES]

    pub(super) async fn open_poolers(&self, name: &Name, server: &Administration<'_>, limits: PoolerLimits) -> Result<(), DeploymentError> {
        let state = self.claimed.claim.with_current_writers().await?;
        let (instance, connectivity) = (self.placement.resources.instances.iter().find(|instance| instance.name() == name).ok_or_else(|| DeploymentError::unplanned(name))?, self.connectivity(&state));
        let entrances = Entrances::new(self.claimed, &connectivity, instance, server, limits).await?;
        let placed = state.services.stored(name)?.instance.poolers.iter().filter_map(|(location, pooler)| Some((location.machine()?, pooler)));
        let opening = placed.map(async |(on, pooler)| {
            let prepared = self.hosts.get(on.name()).and_then(|host| host.runtime.get().zip(host.facts()));
            let Some((Runtime { connection, docker, daemon, installed, .. }, Facts { home, .. })) = prepared else {
                let refreshing = async { entrances.open(on, pooler.port, &Site::reach(&self.claimed, &state, on).await?).await };
                let Some(Err(error)) = OptionFuture::from(pooler.is_ready().then(|| Box::pin(refreshing))).await else { return Ok(()) };
                tracing::warn!(machine = %on, server = %instance.address(), %error, "could not tell its PgBouncer the present logins, so the next copy that starts there does");
                return self.claimed.claim.record_pooler(name, Location::from(Some(on)), None).await;
            };
            entrances.open(on, pooler.port, &Site { connection: connection.clone(), docker: docker.clone(), gateway: daemon.gateway, home: home.clone(), version: installed.clone() }).await
        });
        DeploymentError::settled(opening).await
    }

    pub(super) async fn lead_programs(&self, instance: &Instance<Hosting>) -> Result<(), DeploymentError> {
        let used = self.connectivity(&self.claimed.state()).poolers(instance);
        let ready = used.iter().filter(|on| self.hosts.get(on.name()).is_some_and(|host| host.runtime.initialized()));
        let leading = stream::iter(ready).then(async |on| Box::pin(self.claimed.open_pooler(self, instance, on)).await);
        DeploymentError::collected(leading.collect::<Vec<_>>().await)
    }

    pub(super) async fn lead_from(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) {
        let is_used = self.connectivity(&self.claimed.state()).poolers(instance).contains(on);
        let leading = OptionFuture::from(is_used.then(|| Box::pin(self.claimed.open_pooler(self, instance, on)))).await;
        if let Some(Err(error)) = leading {
            tracing::warn!(machine = %on, server = %instance.address(), %error, "could not start its PgBouncer there, so the next copy that starts there does");
        }
    }
}
