use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use strum::VariantArray;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_certificates::Domain;
use zirbana_docker::ProjectClient;
use zirbana_provisioning::errors::StepError;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{LoadedConfiguration, Proxy};
use zirbana_state::StateFailure;

use super::publications::{PublishError, Unserved, seen};
use super::{Entrances, Entry, LOADS_WITHIN, edge, running_proxy};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::boxed;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::controllers::installed;
use crate::state::work::routes::{Carrier, ConnectorStage, Entrance, Occupancy, OpenConnections, Publication, Withdrawal, WithdrawalCause};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MACHINES]

impl Claimed<'_> {
    pub(crate) async fn vacate_entrance(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let cause = departing(&self.state(), &machine.id);
        self.run.bounded(async || self.claim.current().await.map_err(DeploymentError::from)).await?;
        Box::pin(Entrances::new(self).leave(&machine.id, cause)).await
    }

    pub(crate) async fn readmit_entrance(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> { self.run.bounded(async || Entrances::new(self).readmit(&machine.id).await).await }
}

impl Operator<'_> {
    pub(crate) async fn returnable_entrances(&self, state: &Snapshot) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
        let (unreached, returnable): (BTreeSet<_>, BTreeSet<_>) = state.withdrawn().filter(|(machine, _)| state.may_return(machine)).partition_map(|(machine, withdrawal)| match withdrawal.cause {
            WithdrawalCause::Unreached { .. } => Either::Left(machine),
            WithdrawalCause::Lost | WithdrawalCause::Unserving { .. } | WithdrawalCause::Leaving | WithdrawalCause::Undeclared | WithdrawalCause::Requested { .. } => Either::Right(machine),
        });
        let is_watched = !unreached.is_empty() && installed(&self.partition().await?).await?;
        Ok(if is_watched { returnable } else { &returnable | &unreached })
    }
}

// --- [DEPARTURE]

impl Entrances<'_> {
    pub(crate) async fn leave(&self, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<Vacancy, DeploymentError> {
        let state = self.state();
        match state.entrance(machine).map(|entrance| &entrance.withdrawal) {
            Some(Some(_)) => (),
            Some(None) if !state.is_only_entrance(machine) => self.take_out(&state, machine, cause).await?,
            Some(None) | None => return Ok(Vacancy::Ready),
        }
        self.depart(machine).await
    }

    pub(super) async fn depart(&self, machine: &Id<{ Kind::Machine }>) -> Result<Vacancy, DeploymentError> {
        let state = self.state();
        let occupancy = |state: &Snapshot| state.entrance(machine).and_then(|entrance| entrance.occupancy(Timestamp::now()));
        let Some(occupied) = occupancy(&state) else { return Ok(Vacancy::Ready) };
        let host = if state.is_down(machine.name()) { None } else { Some(self.engine(machine, &state).await) };
        let unpublishing = (occupied == Occupancy::Published).then(|| self.unpublish(machine, host.as_ref()));
        let awaited = OptionFuture::from(unpublishing).await.transpose()?.unwrap_or_default();
        let counting = host.map(async |docker| self.open_connections(&docker?).await);
        let uncounted = match OptionFuture::from(counting).await.transpose() {
            Ok(None) => None,
            Ok(counted) => self.revise(machine, |entrance| Entrance { connections: counted, ..entrance }).await.map(|()| None)?,
            Err(error) => Some(error),
        };
        let state = self.state();
        let Some(occupied) = occupancy(&state) else { return Ok(Vacancy::Ready) };
        let connections = state.entrance(machine).and_then(|entrance| entrance.connections).map(|open| open.to_string());
        let obstacles = awaited.into_iter().chain(uncounted).map(|obstacle| Report::new(obstacle).to_string());
        Ok(Vacancy::Waiting { reason: iter::once(occupied.to_string()).chain(connections).chain(obstacles).join(", ") })
    }

    async fn unpublish(&self, machine: &Id<{ Kind::Machine }>, host: Option<&Result<ProjectClient, DeploymentError>>) -> Result<Vec<DeploymentError>, DeploymentError> {
        let state = self.state();
        let Some(Withdrawal { drain, connectors, .. }) = state.entrance(machine).and_then(|entrance| entrance.withdrawal.as_ref()) else { return Ok(Vec::new()) };
        let addresses = state.own_addresses(machine);
        let named = stream::iter(state.names_at(&addresses)).then(async |host| self.publish_addresses(host).await.err()).collect::<Vec<_>>().await;
        let connected = self.recorded_tunnels(&state).into_iter().filter(|tunnel| connectors.get(tunnel) != Some(&ConnectorStage::Ended)).collect_vec();
        let is_blocked = matches!(host, Some(Err(_))) && !connected.is_empty();
        let docker = host.and_then(|host| host.as_ref().ok());
        let disconnecting = stream::iter(connected.iter().filter(|_| !is_blocked));
        let disconnected = disconnecting.then(async |tunnel| self.disconnect(machine, docker, drain.map_or_default(Duration::from), tunnel, connectors.get(tunnel).copied()).await.err());
        let disconnected = disconnected.collect::<Vec<_>>().await;
        let unrouted = stream::iter(state.carried(machine)).then(async |(workload, _)| {
            let address = workload.child(Segment::Ingress).operation();
            let unrouting = self.briefly([&address], format!("take the routes of {workload} from {machine}"), async |claimed| {
                self.take_out(&claimed.state(), machine, WithdrawalCause::Leaving).await?;
                Ok(claimed.claim.leave_out(&workload, &Carrier::Entrance(machine.clone())).await?)
            });
            unrouting.await.err().map(|error| error.at(workload.clone()))
        });
        let unrouted = unrouted.collect::<Vec<_>>().await;
        let awaited = awaited([named, disconnected, unrouted].into_iter().flatten().flatten())?;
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
        let disconnecting = boxed(|| self.briefly([&address], format!("take the connector of {tunnel} from {machine}"), ending));
        disconnecting.await.map_err(|error| error.at(tunnel.clone()))?;
        record(ConnectorStage::Ended).await
    }

    async fn open_connections(&self, docker: &ProjectClient) -> Result<OpenConnections, DeploymentError> {
        let proxy = running_proxy(docker).await?;
        let traffic = OptionFuture::from(proxy.as_ref().map(Proxy::traffic)).await.transpose()?;
        let entries = Entry::VARIANTS.iter().map(|entry| entry.point().name);
        let count = traffic.map_or(0, |traffic| entries.filter_map(|entry| traffic.connections.get(entry)).sum());
        Ok(OpenConnections { count, at: Timestamp::now() })
    }

    // --- [SERVICE]

    pub(super) async fn in_service<'subjects, T>(
        &self,
        workloads: impl Iterator<Item = &'subjects Address> + Clone,
        mut work: impl AsyncFnMut(&Snapshot) -> Result<T, PublishError>,
    ) -> Result<T, PublishError> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        let is_attended = state.serving().next().is_some();
        let absent = state.entered().filter(|(machine, entrance)| is_attended && entrance.withdrawal.is_none() && !state.retains_work(machine.name()));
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
            match worked {
                Err(PublishError::Unserved { carriers, outcome }) => match unserving(&state, &carriers) {
                    Some(unserving) => leaving = unserving,
                    None => break Err(PublishError::Unserved { carriers, outcome }),
                },
                worked => break worked,
            }
        };
        stream::iter(&left).for_each(async |machine| self.follow_departure(machine).await).await;
        worked
    }

    pub(super) async fn relieve(&self, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.claim.current().await?;
        let serving = state.serving_machines().collect::<BTreeSet<_>>();
        if serving.len() < 2 || !serving.contains(machine) || state.is_only_entrance(machine) {
            return Ok(false);
        }
        let Some(cause) = self.unserved(&state, machine, None).await else { return Ok(false) };
        self.take_out(&state, machine, cause).await?;
        self.follow_departure(machine).await;
        Ok(true)
    }

    async fn follow_departure(&self, machine: &Id<{ Kind::Machine }>) {
        match Box::pin(self.depart(machine)).await {
            Ok(Vacancy::Ready) => (),
            Ok(Vacancy::Waiting { reason }) => tracing::info!(%machine, reason, "its entrance is out of service"),
            Err(error) => tracing::warn!(%machine, error = %Report::new(error), "its entrance was taken out of the routes, and visitors can still be led there"),
        }
    }

    async fn leave_out<'subjects>(&self, workloads: impl Iterator<Item = &'subjects Address> + Clone, leaving: &BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause>) -> Result<(), DeploymentError> {
        let state = self.state();
        let is_named = |machine: &Id<{ Kind::Machine }>| {
            let carrier = Carrier::Entrance(machine.clone());
            workloads.clone().any(|workload| state.publication(workload).is_some_and(|publication| publication.knows(&carrier)))
        };
        let withdrawn = state.withdrawn().filter(|(machine, _)| is_named(machine)).map(|(machine, withdrawal)| (machine, withdrawal.cause.clone()));
        let mut causes = withdrawn.collect::<BTreeMap<_, _>>();
        causes.extend(leaving.clone());
        for (machine, cause) in causes {
            self.take_out(&state, &machine, cause).await?;
            let carrier = Carrier::Entrance(machine);
            for workload in workloads.clone() {
                self.claim.leave_out(workload, &carrier).await?;
            }
        }
        Ok(())
    }

    async fn take_out(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<(), DeploymentError> {
        let withdrawal = Withdrawal::new(state, machine, cause, Timestamp::now());
        match self.state().entrance(machine).and_then(|entrance| entrance.withdrawal.as_ref()) {
            Some(known) if known.covers(&withdrawal) => return Ok(()),
            Some(_) => (),
            None => tracing::warn!(%machine, cause = %withdrawal.cause, "its entrance is taken out, and the others go on"),
        }
        let recording = self.beside([Address::from(machine).child(Segment::Ingress).operation()], async |claimed| {
            let recording = claimed.claim.record_entrance(machine, |known| {
                let known = known?;
                let withdrawal = match known.withdrawal {
                    Some(earlier) => earlier.joined(&withdrawal),
                    None => withdrawal,
                };
                Some(Entrance { withdrawal: Some(withdrawal), ..known })
            });
            Ok(recording.await?)
        });
        recording.await
    }

    async fn revise(&self, machine: &Id<{ Kind::Machine }>, revision: impl FnOnce(Entrance) -> Entrance) -> Result<(), DeploymentError> {
        let address = Address::from(machine).child(Segment::Ingress).operation();
        self.briefly([&address], format!("look after the entrance of {machine}"), async |claimed| Ok(claimed.claim.record_entrance(machine, |known| known.map(revision)).await?)).await?;
        self.claim.current().await?;
        Ok(())
    }

    // --- [RETURN]

    pub(super) async fn resume(&self, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.claim.current().await?;
        let Some(entrance) = state.entrance(machine).filter(|_| self.is_declared(machine) && state.may_return(machine)) else { return Ok(false) };
        match look(self.proxy(&Carrier::Entrance(machine.clone()), &state).await).await {
            Ok((proxy, loaded)) => self.enter(&proxy, &loaded, machine, entrance.exposure.clone(), true).await.map(|()| true),
            Err(unserved) => {
                tracing::debug!(%machine, %unserved, "its entrance stays out of service");
                Ok(false)
            }
        }
    }

    pub(super) async fn readmit(&self, machine: &Id<{ Kind::Machine }>) -> Result<Vacancy, DeploymentError> {
        let state = self.claim.current().await?;
        let Some(entrance) = state.entrance(machine).filter(|_| self.is_declared(machine)) else { return Ok(Vacancy::Ready) };
        if let Some(withdrawal) = &entrance.withdrawal {
            let is_opening = self.returnable_entrances(&state).await?.contains(machine);
            let reason = || format!("the entrance of {machine} has not opened again yet. It was taken out as {}", withdrawal.cause);
            return Ok(if is_opening { Vacancy::Waiting { reason: reason() } } else { Vacancy::Ready });
        }
        let connecting = stream::iter(self.recorded_tunnels(&state)).then(async |tunnel| {
            let address = tunnel.child(Segment::Ingress).operation();
            let connecting = self.briefly([&address], format!("connect {tunnel} at {machine}"), async |claimed| Entrances::new(claimed).connect_at(&tunnel, machine).await);
            match connecting.await {
                Ok(is_connected) => ((!is_connected).then_some(tunnel), None),
                Err(error) => (Some(tunnel.clone()), Some(error.at(tunnel))),
            }
        });
        let (unconnected, disconnected): (Vec<_>, Vec<_>) = connecting.collect::<Vec<_>>().await.into_iter().unzip();
        let unconnected = unconnected.into_iter().flatten().collect::<BTreeSet<_>>();
        if !entrance.unconnected.is_subset(&unconnected) {
            self.revise(machine, |entrance| Entrance { unconnected: &entrance.unconnected & &unconnected, ..entrance }).await?;
        }
        let named = stream::iter(state.outdated_names()?).then(async |host| self.publish_addresses(host).await.err()).collect::<Vec<_>>().await;
        let undeclared = self.end_undeclared(machine).await.err();
        let awaited = awaited(iter::chain(disconnected, named).flatten().chain(undeclared))?;
        if awaited.is_empty()
            && let Err(error) = self.certify_again(machine).await
        {
            tracing::warn!(%machine, error = %Report::new(error), "a hostname has no certificate at its entrance, and the next apply orders one");
        }
        let lacking = state.lacking(machine);
        let unrouted = (!lacking.is_empty()).then(|| format!("the entrance of {machine} does not carry the routes of {} yet", lacking.iter().format(", ")));
        Ok(unrouted.into_iter().chain(awaited.into_iter().map(|awaited| Report::new(awaited).to_string())).map(|reason| Vacancy::Waiting { reason }).collect())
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

fn departing(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> WithdrawalCause { if state.is_lost(machine.name()) { WithdrawalCause::Lost } else { WithdrawalCause::Leaving } }

pub(super) async fn look(located: Result<Option<Proxy<Container>>, DeploymentError>) -> Result<(Proxy<Container>, LoadedConfiguration), Unserved> {
    let proxy = located.map_err(Unserved::Unreached)?.ok_or(Unserved::Absent)?;
    match proxy.answering(LOADS_WITHIN).await {
        Ok(loaded) => Ok((proxy, loaded)),
        Err(failure) => Err(seen(&proxy, &failure).await),
    }
}

fn unserving(state: &Snapshot, carriers: &BTreeMap<Carrier, Unserved>) -> Option<BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause>> {
    let causes = carriers.iter().map(|(carrier, unserved)| match (carrier, unserved) {
        (Carrier::Entrance(machine), Unserved::Absent | Unserved::Unserving(_)) => Some((machine.clone(), WithdrawalCause::Unserving { evidence: unserved.to_string() })),
        (Carrier::Entrance(_), Unserved::Unreached(_)) | (Carrier::ServiceProxy(_), _) => None,
    });
    causes.collect::<Option<BTreeMap<_, _>>>().filter(|causes| state.serving_machines().any(|machine| !causes.contains_key(&machine)))
}

fn awaited(errors: impl IntoIterator<Item = DeploymentError>) -> Result<Vec<DeploymentError>, DeploymentError> {
    let (awaited, failed): (Vec<_>, Vec<_>) = errors.into_iter().partition(|error| error.pending().is_some() || matches!(error.find(), Some(StateFailure::Held { .. })));
    DeploymentError::all(failed).map(|()| awaited)
}
