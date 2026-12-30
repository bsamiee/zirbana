use core::{fmt, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use strum::VariantArray;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_certificates::Domain;
use zirbana_docker::Docker;
use zirbana_provisioning::errors::StepError;
use zirbana_reverse_proxy::traefik::Proxy;
use zirbana_state::StateFailure;

use super::attendance::look;
use super::publications::{PublishError, Unserved};
use super::{Entrances, Entry, LOADS_WITHIN, running_proxy};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::availability::Vacancy;
use crate::state::controllers::installed;
use crate::state::work::routes::{Carrier, ConnectorStage, Entrance, Occupancy, OpenConnections, Withdrawal, WithdrawalCause};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Departure {
    pub entrance: Entrance,
    pub occupancy: Option<Occupancy>,
    pub obstacles: Vec<DeploymentError>,
}

impl fmt::Display for Departure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { entrance: Entrance { connections, .. }, occupancy, obstacles } = self;
        match occupancy {
            None => out.write_str("no visitor is left at its entrance")?,
            Some(Occupancy::Published) => out.write_str("visitors are still led to its entrance")?,
            Some(Occupancy::Cached { until }) => write!(out, "resolvers can still lead visitors to its entrance until {until}")?,
            Some(Occupancy::Connected { until }) => write!(out, "visitors at its entrance have until {until} to finish")?,
        }
        connections.iter().try_for_each(|connections| write!(out, ", {connections}"))?;
        obstacles.iter().try_for_each(|obstacle| write!(out, ", {}", Report::new(obstacle)))
    }
}

impl From<Departure> for Vacancy {
    fn from(departure: Departure) -> Self { departure.occupancy.map_or(Self::Ready, |_| Self::Waiting { reason: departure.to_string() }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DEPARTURE]

pub(crate) async fn vacate(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let cause = if claim.state().is_lost(machine.id.name()) { WithdrawalCause::Lost } else { WithdrawalCause::Leaving };
    Ok(withdraw(run, operator, claim, &machine.id, cause).await?.map_or(Vacancy::Ready, Vacancy::from))
}

pub(crate) async fn withdraw(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<Option<Departure>, DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(&machine.into(), "belongs to no named environment"))?;
    run.bounded(async || claim.current().await.map_err(DeploymentError::from)).await?;
    Box::pin(Entrances::new(&operator.connections(environment), claim).leave(machine, cause)).await
}

impl Entrances<'_> {
    pub(crate) async fn leave(&self, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<Option<Departure>, DeploymentError> {
        let state = self.claim.state();
        match state.entrance(machine).map(|entrance| &entrance.withdrawal) {
            Some(Some(_)) => (),
            Some(None) if !state.is_only_entrance(machine) => self.take_out(&state, machine, cause).await?,
            Some(None) | None => return Ok(None),
        }
        self.depart(machine).await
    }

    pub(super) async fn depart(&self, machine: &Id<{ Kind::Machine }>) -> Result<Option<Departure>, DeploymentError> {
        let state = self.claim.state();
        let Some(entrance) = state.entrance(machine) else { return Ok(None) };
        let Some(occupancy) = entrance.occupancy(Timestamp::now()) else {
            return Ok(Some(Departure { entrance: entrance.clone(), occupancy: None, obstacles: Vec::new() }));
        };
        let (docker, unreached) = match OptionFuture::from((!state.is_down(machine.name())).then(|| self.engine(machine, &state))).await.transpose() {
            Ok(docker) => (docker, None),
            Err(error) => (None, Some(error)),
        };
        let leaving = (occupancy == Occupancy::Published).then(|| self.unpublish(machine, (docker.as_ref(), unreached.is_some())));
        let awaited = OptionFuture::from(leaving).await.transpose()?.unwrap_or_default();
        let (counted, uncounted) = match OptionFuture::from(docker.as_ref().map(|docker| self.open_connections(docker))).await.transpose() {
            Ok(counted) => (counted, None),
            Err(error) => (None, Some(error)),
        };
        if counted.is_some() {
            self.revise(machine, |entrance| Entrance { connections: counted, ..entrance }).await?;
        }
        let state = self.claim.state();
        let obstacles = awaited.into_iter().chain(unreached).chain(uncounted).collect();
        Ok(state.entrance(machine).map(|entrance| Departure { entrance: entrance.clone(), occupancy: entrance.occupancy(Timestamp::now()), obstacles }))
    }

    async fn unpublish(&self, machine: &Id<{ Kind::Machine }>, (docker, is_unreached): (Option<&Docker>, bool)) -> Result<Vec<DeploymentError>, DeploymentError> {
        let state = self.claim.state();
        let addresses = state.own_addresses(machine);
        let named = stream::iter(state.names_at(&addresses)).then(async |host| self.publish_addresses(host).await.err()).collect::<Vec<_>>().await;
        let withdrawal = state.entrance(machine).and_then(|entrance| entrance.withdrawal.as_ref());
        let within = withdrawal.and_then(|withdrawal| withdrawal.drain).map_or_default(Duration::from);
        let connectors = withdrawal.map_or_default(|withdrawal| withdrawal.connectors.clone());
        let tunnels = self.recorded_tunnels(&state).into_iter().filter(|tunnel| connectors.get(tunnel) != Some(&ConnectorStage::Ended)).collect::<Vec<_>>();
        let is_blocked = is_unreached && !tunnels.is_empty();
        let connected = stream::iter(tunnels.iter().filter(|_| !is_unreached)).then(async |tunnel| self.disconnect((machine, docker, within), tunnel, connectors.get(tunnel).copied()).await.err());
        let connected = connected.collect::<Vec<_>>().await;
        let carried = stream::iter(state.carried(machine)).then(async |(workload, _)| self.unroute(machine, &workload).await.err()).collect::<Vec<_>>().await;
        let (awaited, failed): (Vec<_>, Vec<_>) = named.into_iter().chain(connected).chain(carried).flatten().partition(is_awaited);
        DeploymentError::all(failed)?;
        if awaited.is_empty() && !is_blocked {
            let (state, now) = (self.claim.current().await?, Timestamp::now());
            let forgotten = state.cached_until(&addresses).map_or(now, |until| until.max(now));
            self.revise(machine, |entrance| Entrance { withdrawal: entrance.withdrawal.map(|withdrawal| Withdrawal { cached_until: Some(forgotten), ..withdrawal }), ..entrance }).await?;
        }
        Ok(awaited)
    }

    async fn unroute(&self, machine: &Id<{ Kind::Machine }>, workload: &Address) -> Result<(), DeploymentError> {
        let address = workload.child(Segment::Ingress).operation();
        let leaving = self.briefly(&address, format!("take the routes of {workload} from {machine}"), async |claim| {
            self.take_out(&claim.state(), machine, WithdrawalCause::Leaving).await?;
            Ok(claim.leave_out(workload, &Carrier::Entrance(machine.clone())).await?)
        });
        leaving.await.map_err(|error| error.at(workload.clone()))
    }

    async fn disconnect(&self, (machine, docker, within): (&Id<{ Kind::Machine }>, Option<&Docker>, Duration), tunnel: &Address, stage: Option<ConnectorStage>) -> Result<(), DeploymentError> {
        let record = async |stage: ConnectorStage| {
            let recorded = |withdrawal: Withdrawal| Withdrawal { connectors: withdrawal.connectors.into_iter().chain([(tunnel.clone(), stage)]).collect(), ..withdrawal };
            self.revise(machine, |entrance| Entrance { withdrawal: entrance.withdrawal.map(recorded), ..entrance }).await
        };
        let address = tunnel.child(Segment::Ingress).operation();
        let disconnecting = self.briefly(&address, format!("take the connector of {tunnel} from {machine}"), async |claim| {
            let entrances = Entrances::new(self.connections, claim);
            let (carrying, _) = entrances.carrying(&claim.state(), tunnel);
            (!carrying.is_empty()).ok_or_else(|| refused(tunnel, "has no other entrance yet that carries every route behind it"))?;
            match docker {
                Some(docker) => entrances.stop_connector(tunnel, docker, within).await,
                None => entrances.renew_connectors(tunnel, stage, &record).await,
            }
        });
        disconnecting.await.map_err(|error| error.at(tunnel.clone()))?;
        record(ConnectorStage::Ended).await
    }

    async fn open_connections(&self, docker: &Docker) -> Result<OpenConnections, DeploymentError> {
        let proxy = running_proxy(docker, self.connections.project).await?;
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
        let state = self.claim.current().await.map_err(|error| PublishError::Refused(error.into()))?;
        let mut leaving = absent(&state);
        let mut left = BTreeSet::new();
        let worked = loop {
            let state = self.leave_out(workloads.clone(), &leaving).await.map_err(PublishError::Refused)?;
            left.extend(leaving.into_keys());
            match work(&state).await {
                Err(PublishError::Unserved { carriers, outcome }) => match unserving(&state.serving_machines().collect(), &carriers) {
                    Some(unserving) => leaving = unserving,
                    None => break Err(PublishError::Unserved { carriers, outcome }),
                },
                worked => break worked,
            }
        };
        stream::iter(&left).for_each(async |machine| self.report(machine).await).await;
        worked
    }

    pub(super) async fn relieve(&self, docker: &Docker, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.claim.current().await?;
        let serving = state.serving_machines().collect::<BTreeSet<_>>();
        let is_replaceable = serving.len() > 1 && serving.contains(machine) && !state.is_only_entrance(machine);
        let looked = OptionFuture::from(is_replaceable.then(|| Box::pin(look(docker, self.connections.project)))).await;
        let Some(Err(Unserved::Unserving(evidence))) = looked else { return Ok(false) };
        self.take_out(&state, machine, WithdrawalCause::Unserving { evidence }).await?;
        self.report(machine).await;
        Ok(true)
    }

    async fn report(&self, machine: &Id<{ Kind::Machine }>) {
        match Box::pin(self.depart(machine)).await {
            Ok(departure) => departure.iter().for_each(|departure| tracing::warn!(%machine, %departure, "its entrance was taken out, and the others go on")),
            Err(error) => tracing::warn!(%machine, error = %Report::new(error), "its entrance was taken out of the routes, and visitors can still be led there"),
        }
    }

    async fn leave_out<'subjects>(
        &self,
        workloads: impl Iterator<Item = &'subjects Address> + Clone,
        leaving: &BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause>,
    ) -> Result<Arc<Snapshot>, DeploymentError> {
        let state = self.claim.state();
        let withdrawn = state.withdrawn().map(|(machine, withdrawal)| (machine, withdrawal.cause.clone())).chain(leaving.clone()).collect::<BTreeMap<_, _>>();
        let is_named = |machine: &Id<{ Kind::Machine }>| {
            let carrier = Carrier::Entrance(machine.clone());
            workloads.clone().any(|workload| state.publication(workload).is_some_and(|publication| publication.knows(&carrier)))
        };
        let withdrawn = withdrawn.into_iter().filter(|(machine, _)| leaving.contains_key(machine) || is_named(machine));
        let leaving = stream::iter(withdrawn).then(async |(machine, cause)| {
            self.take_out(&state, &machine, cause).await?;
            let carrier = Carrier::Entrance(machine);
            stream::iter(workloads.clone()).then(async |workload| self.claim.leave_out(workload, &carrier).await).try_collect::<()>().await.map_err(DeploymentError::from)
        });
        leaving.try_collect::<()>().await?;
        Ok(self.claim.state())
    }

    async fn take_out(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause) -> Result<(), DeploymentError> {
        let withdrawal = Withdrawal::new(state, machine, cause, Timestamp::now());
        if self.claim.state().entrance(machine).and_then(|entrance| entrance.withdrawal.as_ref()).is_some_and(|known| known.covers(&withdrawal)) {
            return Ok(());
        }
        let address = Address::from(machine).child(Segment::Ingress).operation();
        let recording = self.operating(&address, async |claim| {
            let recording = claim.record_entrance(machine, |known| {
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
        self.briefly(&address, format!("take the entrance of {machine} out of service"), async |claim| Ok(claim.record_entrance(machine, |known| known.map(revision)).await?)).await?;
        self.claim.current().await?;
        Ok(())
    }

    // --- [RETURN]

    pub(super) async fn resume(&self, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.claim.current().await?;
        let Some(entrance) = state.entrance(machine).filter(|_| self.is_declared(machine) && state.may_return(machine)) else { return Ok(false) };
        let unanswered = |error: DeploymentError| tracing::debug!(%machine, error = %Report::new(error), "its entrance stays out of service");
        let Ok(docker) = self.engine(machine, &state).await.map_err(unanswered) else { return Ok(false) };
        let Ok(Some(proxy)) = running_proxy(&docker, self.connections.project).await.map_err(unanswered) else { return Ok(false) };
        let Ok(loaded) = proxy.answering(LOADS_WITHIN).await.map_err(DeploymentError::from).map_err(unanswered) else { return Ok(false) };
        self.enter((&proxy, &loaded), machine, entrance.exposure.clone(), true).await.map(|()| true)
    }

    pub(super) async fn readmit(&self, machine: &Id<{ Kind::Machine }>) -> Result<Vacancy, DeploymentError> {
        let state = self.claim.current().await?;
        let Some(entrance) = state.entrance(machine).filter(|_| self.is_declared(machine)) else { return Ok(Vacancy::Ready) };
        if let Some(withdrawal) = &entrance.withdrawal {
            let is_opening = returnable(self.connections.operator, &state).await?.contains(machine);
            let reason = || format!("the entrance of {machine} has not opened again yet. It was taken out as {}", withdrawal.cause);
            return Ok(if is_opening { Vacancy::Waiting { reason: reason() } } else { Vacancy::Ready });
        }
        let tunnels = self.recorded_tunnels(&state);
        if entrance.unconnected.iter().any(|tunnel| !tunnels.contains(tunnel)) {
            self.revise(machine, |entrance| Entrance { unconnected: entrance.unconnected.into_iter().filter(|tunnel| tunnels.contains(tunnel)).collect(), ..entrance }).await?;
        }
        let connected = stream::iter(&tunnels).then(async |tunnel| self.reconnect(machine, tunnel).await.err()).collect::<Vec<_>>().await;
        let named = stream::iter(state.outdated_names()?).then(async |host| self.publish_addresses(host).await.err()).collect::<Vec<_>>().await;
        let left = self.end_undeclared(machine).await.err();
        let (awaited, failed): (Vec<_>, Vec<_>) = iter::chain(connected, named).flatten().chain(left).partition(is_awaited);
        DeploymentError::all(failed)?;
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
        let state = self.claim.current().await?;
        let ordered = self.routed().filter(|routed| state.name(&routed.hostname).is_some() && self.is_ordered(routed, &state)).filter_map(|routed| routed.hostname.as_ref().parse::<Domain>().ok());
        let ordered = ordered.collect::<BTreeSet<_>>();
        if ordered.is_empty() {
            return Ok(());
        }
        let docker = self.engine(machine, &state).await?;
        let Some(proxy) = running_proxy(&docker, self.connections.project).await? else { return Ok(()) };
        let ordering = ordered.iter().map(async |domain| proxy.certify(domain, LOADS_WITHIN).await.map_err(DeploymentError::from));
        let ordered = DeploymentError::collected(join_all(ordering).await).map(drop);
        self.keep_ordered(machine, &proxy).await;
        ordered
    }

    async fn reconnect(&self, machine: &Id<{ Kind::Machine }>, tunnel: &Address) -> Result<(), DeploymentError> {
        let address = tunnel.child(Segment::Ingress).operation();
        let connecting = self.briefly(&address, format!("connect {tunnel} at {machine}"), async |claim| Entrances::new(self.connections, claim).connect_at(tunnel, machine).await);
        let is_connected = connecting.await.map_err(|error| error.at(tunnel.clone()))?;
        if is_connected && self.claim.state().entrance(machine).is_some_and(|entrance| entrance.unconnected.contains(tunnel)) {
            self.revise(machine, |entrance| Entrance { unconnected: entrance.unconnected.into_iter().filter(|other| other != tunnel).collect(), ..entrance }).await?;
        }
        Ok(())
    }
}

pub(crate) async fn returnable(operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
    let withdrawn = state.withdrawn().filter(|(machine, _)| state.may_return(machine)).collect::<Vec<_>>();
    let is_unreached = |withdrawal: &Withdrawal| matches!(withdrawal.cause, WithdrawalCause::Unreached { .. });
    let is_watched = withdrawn.iter().any(|(_, withdrawal)| is_unreached(withdrawal)) && installed(&operator.store().await?.environment(&operator.name())).await?;
    Ok(withdrawn.into_iter().filter(|(_, withdrawal)| !(is_watched && is_unreached(withdrawal))).map(|(machine, _)| machine).collect())
}

pub(crate) async fn readmit(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(&(&machine.id).into(), "belongs to no named environment"))?;
    run.bounded(async || Entrances::new(&operator.connections(environment), claim).readmit(&machine.id).await).await
}

// --- [EVIDENCE]

fn absent(state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause> {
    let is_attended = state.serving().next().is_some();
    let absent = state.entered().filter(|(machine, entrance)| is_attended && entrance.withdrawal.is_none() && !state.retains_work(machine.name()));
    absent.map(|(machine, _)| if state.is_lost(machine.name()) { (machine, WithdrawalCause::Lost) } else { (machine, WithdrawalCause::Leaving) }).collect()
}

fn unserving(serving: &BTreeSet<Id<{ Kind::Machine }>>, carriers: &BTreeMap<Carrier, Unserved>) -> Option<BTreeMap<Id<{ Kind::Machine }>, WithdrawalCause>> {
    let causes = carriers.iter().map(|(carrier, unserved)| match (carrier, unserved) {
        (Carrier::Entrance(machine), Unserved::Unserving(evidence)) => Some((machine.clone(), WithdrawalCause::Unserving { evidence: evidence.clone() })),
        (Carrier::Entrance(_) | Carrier::ServiceProxy(_), _) => None,
    });
    causes.collect::<Option<BTreeMap<_, _>>>().filter(|causes| serving.iter().any(|machine| !causes.contains_key(machine)))
}

fn is_awaited(error: &DeploymentError) -> bool { error.pending().is_some() || matches!(error.find(), Some(StateFailure::Held { .. })) }
