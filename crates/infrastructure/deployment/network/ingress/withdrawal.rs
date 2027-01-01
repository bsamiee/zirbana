use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{Stream, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use strum::VariantArray;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_certificates::Domain;
use zirbana_docker::ProjectClient;
use zirbana_monitoring::contact::{Contact, Silence};
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{LoadedConfiguration, Proxy};
use zirbana_state::Scope;

use super::publications::{PublishError, Unserved};
use super::{Entrances, Entry, LOADS_WITHIN, edge, running_proxy};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::boxed;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::controllers::installed;
use crate::state::work::routes::{Carrier, ConnectorStage, Entrance, Occupancy, OpenConnections, Publication, Withdrawal, WithdrawalCause};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MACHINES]

impl Claimed<'_> {
    pub(crate) async fn vacate_entrance(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let state = self.run.bounded(async || self.claim.current().await.map_err(DeploymentError::from)).await?;
        Box::pin(Entrances::new(self).leave(&machine.id, departing(&state, &machine.id))).await
    }

    pub(crate) async fn entrance_readiness(&self, machine: &Machine) -> Result<(), DeploymentError> { self.run.bounded(async || Entrances::new(self).readiness(&machine.id).await).await }
    pub(crate) async fn readmit_entrance(&self, machine: &Machine) -> Result<(), DeploymentError> { self.run.bounded(async || Entrances::new(self).readmit(&machine.id).await).await }
}

impl Operator<'_> {
    pub(crate) async fn returnable_entrances(&self, state: &Snapshot) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
        let withdrawn = state.withdrawn().filter(|(machine, _)| state.may_return(machine));
        let (over, unreached): (Vec<_>, Vec<_>) = withdrawn.partition(|(_, withdrawal)| withdrawal.is_over(None::<&Contact<Address, Address>>));
        let is_watched = !unreached.is_empty() && installed(&self.partition().await?).await?;
        Ok(over.into_iter().chain(unreached.into_iter().filter(|_| !is_watched)).map(|(machine, _)| machine).collect())
    }
}

// --- [DEPARTURE]

impl Entrances<'_> {
    pub(super) async fn leave(&self, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<(), DeploymentError> {
        let state = self.state();
        if state.entrance(machine).is_some_and(|entrance| entrance.withdrawal.is_none()) && !state.is_only_entrance(machine) {
            self.take_out(&state, machine, cause).await?;
        }
        self.depart(machine).await
    }

    pub(crate) async fn depart(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.state();
        let occupancy = |state: &Snapshot| state.entrance(machine).and_then(|entrance| entrance.occupancy(Timestamp::now()));
        let Some(occupied) = occupancy(&state) else { return Ok(()) };
        let host = if state.target(machine.name()).is_down() { None } else { Some(self.engine(machine, &state).await) };
        let unpublishing = (occupied == Occupancy::Published).then(|| self.unpublish(machine, host.as_ref()));
        let awaited = OptionFuture::from(unpublishing).await.transpose()?.unwrap_or_default();
        let counting = host.map(async |docker| self.open_connections(&docker?).await);
        let uncounted = match OptionFuture::from(counting).await.transpose() {
            Ok(None) => None,
            Ok(counted) => self.revise(machine, |entrance| Entrance { connections: counted, ..entrance }).await.map(|()| None)?,
            Err(error) => Some(error),
        };
        let state = self.state();
        let Some(occupied) = occupancy(&state) else { return Ok(()) };
        let connections = state.entrance(machine).and_then(|entrance| entrance.connections).map(|open| open.to_string());
        let obstacles = awaited.into_iter().chain(uncounted).map(|obstacle| obstacle.to_string());
        Err(DeploymentError::waiting(iter::once(occupied.to_string()).chain(connections).chain(obstacles).join(", ")))
    }

    async fn unpublish(&self, machine: &Id<{ Kind::Machine }>, host: Option<&Result<ProjectClient, DeploymentError>>) -> Result<Vec<DeploymentError>, DeploymentError> {
        let state = self.state();
        let Some(Withdrawal { drain, connectors, .. }) = state.withdrawal(machine) else { return Ok(Vec::new()) };
        let addresses = state.own_addresses(machine);
        let naming = stream::iter(state.names_at(&addresses)).then(async |host| self.publish_addresses(host).await);
        let connected = self.recorded_tunnels(&state).into_iter().filter(|tunnel| connectors.get(tunnel) != Some(&ConnectorStage::Ended)).collect_vec();
        let is_blocked = matches!(host, Some(Err(_))) && !connected.is_empty();
        let docker = host.and_then(|host| host.as_ref().ok());
        let disconnecting = stream::iter(connected.iter().filter(|_| !is_blocked));
        let disconnecting = disconnecting.then(async |tunnel| self.disconnect(machine, docker, drain.map_or_default(Duration::from), tunnel, connectors.get(tunnel).copied()).await);
        let unrouting = stream::iter(state.carried(machine)).then(async |(workload, _)| {
            let address = workload.child(Segment::Ingress).operation();
            let unrouting = self.briefly([&address], async |claimed| {
                self.take_out(&claimed.state(), machine, WithdrawalCause::Leaving).await?;
                Ok(claimed.claim.leave_out([&workload], &Carrier::Entrance(machine.clone())).await?)
            });
            unrouting.await.map_err(|error| error.at(workload.clone()))
        });
        let awaited = Box::pin(awaited(naming.chain(disconnecting).chain(unrouting))).await?;
        if awaited.is_empty() && !is_blocked {
            let (state, now) = (self.claim.current().await?, Timestamp::now());
            let cached_until = Some(state.cached_until(&addresses).map_or(now, |until| until.max(now)));
            self.revise(machine, |entrance| Entrance { withdrawal: entrance.withdrawal.map(|withdrawal| Withdrawal { cached_until, ..withdrawal }), ..entrance }).await?;
        }
        Ok(awaited)
    }

    async fn disconnect(&self, machine: &Id<{ Kind::Machine }>, docker: Option<&ProjectClient>, within: Duration, tunnel: &Address, stage: Option<ConnectorStage>) -> Result<(), DeploymentError> {
        let record = async |stage: ConnectorStage| {
            let recorded = |withdrawal: Withdrawal| Withdrawal { connectors: withdrawal.connectors.into_iter().chain([(tunnel.clone(), stage)]).collect(), ..withdrawal };
            self.revise(machine, |entrance| Entrance { withdrawal: entrance.withdrawal.map(recorded), ..entrance }).await
        };
        let address = tunnel.child(Segment::Ingress).operation();
        let ending = async |claimed: &Claimed<'_>| {
            let (entrances, state) = (Entrances::new(claimed), claimed.state());
            (!entrances.carrying(&state, tunnel).is_empty()).ok_or_else(|| refused(tunnel, "has no other entrance yet that carries every route behind it"))?;
            match (docker, state.object(tunnel)) {
                (Some(docker), _) => edge::end_connectors(docker, |own, _| own == tunnel, within).await,
                (None, Some(object)) => entrances.renew_connectors(tunnel, object, stage, &record).await,
                (None, None) => Ok(()),
            }
        };
        let disconnecting = boxed(|| self.briefly([&address], ending));
        disconnecting.await.map_err(|error| error.at(tunnel.clone()))?;
        record(ConnectorStage::Ended).await
    }

    async fn open_connections(&self, docker: &ProjectClient) -> Result<OpenConnections, DeploymentError> {
        let proxy = running_proxy(docker, &self.entrance()).await?;
        let traffic = OptionFuture::from(proxy.as_ref().map(Proxy::traffic)).await.transpose()?;
        let entries = Entry::VARIANTS.iter().map(|entry| entry.point().name);
        let count = traffic.map_or(0, |traffic| entries.filter_map(|entry| traffic.connections.get(entry)).sum());
        Ok(OpenConnections { count, at: Timestamp::now() })
    }
}

// --- [SERVICE]

impl Entrances<'_> {
    pub(super) async fn in_service<'subjects>(
        &self,
        workloads: impl Iterator<Item = &'subjects Address> + Clone,
        mut work: impl AsyncFnMut(&Snapshot) -> Result<(), PublishError>,
    ) -> Result<(), PublishError> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        let is_attended = state.serving().next().is_some();
        let absent = state.entered().filter(|(machine, entrance)| is_attended && entrance.withdrawal.is_none() && !state.target(machine.name()).retains_work());
        let mut leaving = absent.map(|(machine, _)| (machine.clone(), departing(&state, &machine))).collect::<BTreeMap<_, _>>();
        let mut left = BTreeSet::new();
        let worked = loop {
            self.leave_out(workloads.clone(), &leaving).await?;
            left.extend(leaving.into_keys());
            let state = self.state();
            let interrupted = workloads.clone().filter(|workload| state.publication(workload).is_some_and(Publication::is_switching));
            let worked = match Box::pin(self.go_back(&state, interrupted)).await {
                Ok(()) => work(&self.state()).await,
                Err(error) => Err(error),
            };
            match &worked {
                Err(PublishError::Unserved { carriers, .. }) if let Some(unserving) = unserving(&state, carriers) => leaving = unserving,
                Ok(()) | Err(_) => break worked,
            }
        };
        stream::iter(&left).for_each(async |machine| self.follow_departure(machine).await).await;
        worked
    }

    pub(crate) async fn relieve(&self, machine: &Id<{ Kind::Machine }>, silence: Option<&Silence>) -> Result<bool, DeploymentError> {
        let state = self.claim.current().await?;
        let serving = state.serving_machines().collect::<BTreeSet<_>>();
        if serving.len() < 2 || !serving.contains(machine) || state.is_only_entrance(machine) {
            return Ok(false);
        }
        let Some(cause) = self.unserved(&state, machine, silence).await else { return Ok(false) };
        self.take_out(&state, machine, cause).await?;
        self.follow_departure(machine).await;
        Ok(true)
    }

    async fn follow_departure(&self, machine: &Id<{ Kind::Machine }>) {
        match Box::pin(self.depart(machine)).await {
            Ok(()) => (),
            Err(reason) if reason.is_waiting() => tracing::info!(%machine, %reason, "its entrance is out of service"),
            Err(error) => tracing::warn!(%machine, %error, "its entrance was taken out of the routes, and visitors can still be led there"),
        }
    }

    async fn leave_out<'subjects>(&self, workloads: impl Iterator<Item = &'subjects Address> + Clone, leaving: &BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause>) -> Result<(), DeploymentError> {
        let state = self.state();
        let is_named = |machine: &Id<{ Kind::Machine }>| {
            let carrier = Carrier::Entrance(machine.clone());
            workloads.clone().any(|workload| state.publication(workload).is_some_and(|publication| publication.knows(&carrier)))
        };
        let withdrawn = state.withdrawn().filter(|(machine, _)| is_named(machine)).map(|(machine, withdrawal)| (machine, withdrawal.cause.clone()));
        let causes = withdrawn.chain(leaving.clone()).collect::<BTreeMap<_, _>>();
        for (machine, cause) in causes {
            self.take_out(&state, &machine, cause).await?;
            self.claim.leave_out(workloads.clone(), &Carrier::Entrance(machine)).await?;
        }
        Ok(())
    }

    async fn take_out(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<(), DeploymentError> {
        let withdrawal = Withdrawal::new(state, machine, cause, Timestamp::now());
        match self.state().withdrawal(machine) {
            Some(known) if known.covers(&withdrawal) => return Ok(()),
            Some(_) => (),
            None => tracing::warn!(%machine, cause = %withdrawal.cause, "its entrance is taken out, and the others go on"),
        }
        let withdrawn = |known: Entrance| Entrance { withdrawal: Some(known.withdrawal.into_iter().fold(withdrawal, |later, earlier| earlier.joined(&later))), ..known };
        let recording = async |claimed: &Claimed<'_>| Ok(claimed.claim.record_entrance(machine, |known| known.map(withdrawn)).await?);
        self.beside([Address::from(machine).child(Segment::Ingress).operation()], recording).await
    }

    async fn revise(&self, machine: &Id<{ Kind::Machine }>, revision: impl FnOnce(Entrance) -> Entrance) -> Result<(), DeploymentError> {
        let address = Address::from(machine).child(Segment::Ingress).operation();
        self.briefly([&address], async |claimed| Ok(claimed.claim.record_entrance(machine, |known| known.map(revision)).await?)).await
    }
}

// --- [RETURN]

impl Entrances<'_> {
    pub(crate) async fn resume(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        if let Some(entrance) = state.entrance(machine).filter(|_| self.is_entrance(machine) && state.may_return(machine)) {
            match look(self.proxy(&Carrier::Entrance(machine.clone()), &state).await).await {
                Ok((proxy, loaded)) => return self.enter(&proxy, &loaded, machine, entrance.exposure.clone(), true).await,
                Err(unserved) => tracing::debug!(%machine, %unserved, "its entrance stays out of service"),
            }
        }
        self.depart(machine).await
    }

    pub(crate) async fn readmit(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (unready, state) = (DeploymentError::waited(self.readiness(machine).await)?, self.state());
        let Some(entrance) = state.entrance(machine).filter(|entrance| self.is_entrance(machine) && entrance.withdrawal.is_none()) else { return unready.map_or(Ok(()), Err) };
        let tunnels = self.recorded_tunnels(&state);
        let connecting = stream::iter(&tunnels).then(async |tunnel| {
            let address = tunnel.child(Segment::Ingress).operation();
            let connecting = self.briefly([&address], async |claimed| Entrances::new(claimed).reconnect(tunnel, machine).await);
            connecting.await.map(|is_connected| is_connected.then_some(tunnel)).map_err(|error| error.at(tunnel.clone()))
        });
        let (connected, disconnected): (Vec<_>, Vec<_>) = connecting.collect::<Vec<_>>().await.into_iter().partition_result();
        let unconnected = tunnels.iter().filter(|tunnel| entrance.unconnected.contains(*tunnel) && !connected.contains(&Some(*tunnel))).cloned().collect::<BTreeSet<_>>();
        if unconnected != entrance.unconnected {
            self.revise(machine, |entrance| Entrance { unconnected, ..entrance }).await?;
        }
        let naming = stream::iter(state.outdated_names()?).then(async |host| self.publish_addresses(host).await);
        let awaited = awaited(stream::iter(disconnected.into_iter().map(Err)).chain(naming)).await?;
        if awaited.is_empty()
            && let Err(error) = self.certify_again(machine).await
        {
            tracing::warn!(%machine, %error, "a hostname has no certificate at its entrance, and the next apply orders one");
        }
        DeploymentError::all(unready.into_iter().chain(awaited.into_iter().map(DeploymentError::waiting)))
    }

    async fn readiness(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let Some(entrance) = state.entrance(machine).filter(|_| self.is_entrance(machine)) else { return Ok(()) };
        let (lacking, returnable) = (state.lacking(machine), self.returnable_entrances(&state).await?);
        let closed = entrance.withdrawal.as_ref().filter(|_| returnable.contains(machine));
        let closed = closed.map(|withdrawal| format!("the entrance of {machine} has not opened again yet. It was taken out as {}", withdrawal.cause));
        let unrouted = (!lacking.is_empty()).then(|| format!("the entrance of {machine} does not carry the routes of {} yet", lacking.iter().format(", ")));
        DeploymentError::all(closed.into_iter().chain(unrouted).map(DeploymentError::waiting))
    }

    async fn certify_again(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, carrier) = (self.claim.current().await?, Carrier::Entrance(machine.clone()));
        let ordered = self.routed().filter(|routed| state.name(&routed.hostname).is_some() && self.is_ordered(routed, &state)).filter_map(|routed| routed.hostname.as_ref().parse::<Domain>().ok());
        let ordered = ordered.collect::<BTreeSet<_>>();
        if ordered.is_empty() {
            return Ok(());
        }
        let Some(proxy) = self.proxy(&carrier, &state).await? else { return Ok(()) };
        Ok(self.order(&carrier, &proxy, &ordered, LOADS_WITHIN).await?)
    }
}

// --- [EVIDENCE]

impl Operator<'_> {
    pub(crate) async fn attended(&self, machine: &Id<{ Kind::Machine }>, work: impl AsyncFnOnce(&Entrances<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let scope = Scope::write([Address::from(machine).child(Segment::Ingress).operation()]);
        let attending = self.claimed(scope, format!("look after the entrance of {machine}"), async |claimed| {
            let waiting = DeploymentError::waited(work(&Entrances::new(claimed)).await)?;
            waiting.into_iter().for_each(|reason| tracing::info!(%machine, %reason, "its entrance waits"));
            Ok(())
        });
        Box::pin(attending).await.map_err(|error| error.at(machine))
    }

    pub(crate) async fn unserved(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>, silence: Option<&Silence>) -> Option<WithdrawalCause> {
        let declared = self.declared_machine(machine, state)?;
        let locating = async { running_proxy(&self.docker(declared, state).await?, &self.entrance()).await };
        match (look(locating.await).await, silence) {
            (Err(unserved @ (Unserved::Absent | Unserved::Unserving(_))), _) => Some(WithdrawalCause::Unserving { evidence: unserved.to_string() }),
            (Ok(_) | Err(Unserved::Unreached(_)), Some(Silence { since, observers, of })) =>
                Some(WithdrawalCause::Unreached { evidence: format!("{observers} of {of} controllers get no answer there since {since}") }),
            (Err(Unserved::Unreached(error)), None) => {
                tracing::debug!(%machine, %error, "nobody knows whether its entrance serves");
                let confirmed = self.confirmed_loss(state, declared).await.unwrap_or_else(|error| {
                    tracing::debug!(%machine, %error, "its supplier did not say how it is");
                    None
                });
                confirmed.map(|evidence| WithdrawalCause::Unserving { evidence })
            }
            (Ok(_), None) => None,
        }
    }
}

pub(super) async fn look(located: Result<Option<Proxy<Container>>, DeploymentError>) -> Result<(Proxy<Container>, LoadedConfiguration), Unserved> {
    let proxy = located.map_err(Unserved::Unreached)?.ok_or(Unserved::Absent)?;
    match proxy.answering(LOADS_WITHIN).await {
        Ok(loaded) => Ok((proxy, loaded)),
        Err(failure) => Err(proxy.outage(&failure).await.into()),
    }
}

fn departing(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> WithdrawalCause { if state.target(machine.name()).is_lost() { WithdrawalCause::Lost } else { WithdrawalCause::Leaving } }

fn unserving(state: &Snapshot, carriers: &BTreeMap<Carrier, Unserved>) -> Option<BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause>> {
    let causes = carriers.iter().map(|(carrier, unserved)| match (carrier, unserved) {
        (Carrier::Entrance(machine), Unserved::Absent | Unserved::Unserving(_)) => Some((machine.clone(), WithdrawalCause::Unserving { evidence: unserved.to_string() })),
        (Carrier::Entrance(_), Unserved::Unreached(_)) | (Carrier::ServiceProxy(_), _) => None,
    });
    causes.collect::<Option<BTreeMap<_, _>>>().filter(|causes| state.serving_machines().any(|machine| !causes.contains_key(&machine)))
}

async fn awaited(outcomes: impl Stream<Item = Result<(), DeploymentError>>) -> Result<Vec<DeploymentError>, DeploymentError> {
    let errors = outcomes.filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await;
    let (awaited, failed): (Vec<_>, Vec<_>) = errors.into_iter().partition(|error| error.is_unfinished() || error.is_held());
    DeploymentError::all(failed).map(|()| awaited)
}
