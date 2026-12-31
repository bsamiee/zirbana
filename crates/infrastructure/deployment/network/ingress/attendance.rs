use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Ingress;
use zirbana_monitoring::contact::{Contact, Silence, StoreTime, losses};
use zirbana_state::Scope;

use super::publications::Unserved;
use super::withdrawal::look;
use super::{Entrances, running_proxy};
use crate::DeploymentError;
use crate::application::Platform;
use crate::observation::Contacts;
use crate::operator::Operator;
use crate::releases::fleet::Selection;
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::work::routes::WithdrawalCause;

// --- [TYPES] ---------------------------------------------------------------------------

type Visits = BTreeMap<Address, Contact<Id<{ Kind::Machine }>, Address>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Return,
    Depart,
    Join,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn attend_entrances(&self) -> Result<(), DeploymentError> {
        let ended = tokio::join!(Box::pin(self.review_entrances()), Box::pin(self.renew_certificates()), Box::pin(self.advance_zone_moves()));
        DeploymentError::all(<[_; 3]>::from(ended).into_iter().filter_map(Result::err))
    }

    async fn review_entrances(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if state.is_stopped() {
            return Ok(());
        }
        let Contacts { roster, routes, .. } = self.run.bounded(async || self.contacts().await).await?;
        let visits = visited(routes);
        let judged = Box::pin(self.withdraw_unserving(&state, &visits, roster.at)).await;
        let due = state.entered().filter_map(|(machine, _)| Some((state.turn(&machine, &visits, false).filter(|turn| *turn != Turn::Join)?, machine)));
        let turns = stream::iter(due).then(async |(turn, machine)| self.take_turn(&machine, turn).await.map(|is_back| is_back.then_some(machine)));
        let (returned, failed): (Vec<_>, Vec<_>) = turns.collect::<Vec<_>>().await.into_iter().partition_result();
        let admitted = Box::pin(self.admit_entrances(&returned.into_iter().flatten().collect(), &visits)).await;
        DeploymentError::all(failed.into_iter().chain([judged.err(), admitted.err()].into_iter().flatten()))
    }
}

fn is_changing(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool { state.in_transition(machine.name()).is_some() }

fn scope(machine: &Id<{ Kind::Machine }>) -> Scope { Scope::write([Address::from(machine).child(Segment::Ingress).operation()]) }

impl Snapshot {
    fn turn(&self, machine: &Id<{ Kind::Machine }>, visits: &Visits, joins: bool) -> Option<Turn> {
        let entrance = self.entrance(machine).filter(|_| !is_changing(self, machine))?;
        match &entrance.withdrawal {
            Some(withdrawal) if self.may_return(machine) && withdrawal.is_over(visits.get(&Address::from(machine))) => Some(Turn::Return),
            Some(_) => entrance.occupancy(Timestamp::now()).map(|_| Turn::Depart),
            None => (joins || !entrance.unconnected.is_empty() || !self.lacking(machine).is_empty()).then_some(Turn::Join),
        }
    }
}

// --- [EVIDENCE]

fn visited(routes: Visits) -> Visits {
    let visits = routes.into_iter().filter_map(|(route, seen)| Some((route.parent()?, seen)));
    let together = visits.into_grouping_map().reduce(|known, _, next| match (&known, &next) {
        (Contact::Reachable { at, .. }, Contact::Reachable { at: later, .. }) if later > at => next,
        (Contact::Reachable { .. }, _) | (Contact::Silent(_), Contact::Unknown { .. }) => known,
        (_, Contact::Reachable { .. }) | (Contact::Unknown { .. }, _) => next,
        (Contact::Silent(one), Contact::Silent(other)) => Contact::Silent(Silence { since: one.since.max(other.since), observers: one.observers.min(other.observers), of: one.of }),
    });
    together.into_iter().collect()
}

impl Operator<'_> {
    pub(super) async fn unserved(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>, silence: Option<&Silence>) -> Option<WithdrawalCause> {
        let declared = self.declared_machine(machine, state)?;
        let locating = async { running_proxy(&self.docker(declared, state).await?).await };
        match (look(locating.await).await, silence) {
            (Err(unserved @ (Unserved::Absent | Unserved::Unserving(_))), _) => Some(WithdrawalCause::Unserving { evidence: unserved.to_string() }),
            (Ok(_) | Err(Unserved::Unreached(_)), Some(Silence { since, observers, of })) =>
                Some(WithdrawalCause::Unreached { evidence: format!("{observers} of {of} controllers get no answer there since {since}") }),
            (Err(Unserved::Unreached(error)), None) => {
                tracing::debug!(%machine, error = %Report::new(error), "nobody knows whether its entrance serves");
                let confirmed = self.confirmed_loss(state, declared).await.unwrap_or_else(|error| {
                    tracing::debug!(%machine, error = %Report::new(error), "its supplier did not say how it is");
                    None
                });
                confirmed.map(|evidence| WithdrawalCause::Unserving { evidence })
            }
            (Ok(_), None) => None,
        }
    }

    // --- [TURNS]

    async fn withdraw_unserving(&self, state: &Snapshot, visits: &Visits, at: StoreTime) -> Result<(), DeploymentError> {
        let serving = state.serving_machines().collect::<BTreeSet<_>>();
        if serving.len() < 2 {
            return Ok(());
        }
        let watched = serving.iter().filter_map(|machine| visits.get_key_value(&Address::from(machine)));
        let losses = losses(watched, |_| false, Duration::ZERO, at).filter_map(|(machine, verdict)| Some((machine, verdict.ok()?))).collect::<BTreeMap<_, _>>();
        let is_doubtful =
            |machine: &&Id<{ Kind::Machine }>| !is_changing(state, machine) && !matches!(visits.get(&Address::from(*machine)), Some(Contact::Reachable { missed_by, .. }) if missed_by.is_empty());
        let looking = serving.iter().filter(is_doubtful).map(async |machine| self.unserved(state, machine, losses.get(&Address::from(machine))).await.map(|_| machine));
        let failing = join_all(looking).await.into_iter().flatten().collect::<BTreeSet<_>>();
        let leaving = stream::iter(failing.iter().filter(|_| failing.len() < serving.len())).then(async |&machine| {
            let leaving = self.claimed(scope(machine), format!("take the entrance of {machine} out of service"), async |claimed| {
                let state = claimed.claim.current().await?;
                let Some(cause) = Box::pin(claimed.unserved(&state, machine, losses.get(&Address::from(machine)))).await else { return Ok(()) };
                Box::pin(Entrances::new(claimed).leave(machine, cause)).await.map(drop)
            });
            Box::pin(leaving).await.err().map(|error| error.at(machine))
        });
        DeploymentError::all(leaving.collect::<Vec<_>>().await.into_iter().flatten())
    }

    async fn take_turn(&self, machine: &Id<{ Kind::Machine }>, turn: Turn) -> Result<bool, DeploymentError> {
        let taking = self.claimed(scope(machine), format!("look after the entrance of {machine}"), async |claimed| {
            let entrances = Entrances::new(claimed);
            let is_back = turn == Turn::Return && Box::pin(entrances.resume(machine)).await?;
            let vacancy = match turn {
                Turn::Return if is_back => Vacancy::Ready,
                Turn::Return | Turn::Depart => Box::pin(entrances.depart(machine)).await?,
                Turn::Join => Box::pin(entrances.readmit(machine)).await?,
            };
            if let Vacancy::Waiting { reason } = vacancy {
                tracing::info!(%machine, reason, "its entrance waits");
            }
            Ok(is_back)
        });
        Box::pin(taking).await.map_err(|error| error.at(machine))
    }

    async fn admit_entrances(&self, returned: &BTreeSet<Id<{ Kind::Machine }>>, visits: &Visits) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let declared = self.environment.ingress.iter().flat_map(Ingress::machines).collect::<BTreeSet<_>>();
        if state.entered().any(|(machine, _)| !declared.contains(&machine)) {
            return Ok(());
        }
        let is_outdated = !state.outdated_names()?.is_empty();
        let is_joining = |machine: &Id<{ Kind::Machine }>| state.turn(machine, visits, is_outdated || returned.contains(machine)) == Some(Turn::Join);
        let joining = state.entered().map(|(machine, _)| machine).filter(is_joining).collect::<Vec<_>>();
        let owners = state.incomplete().iter().map(|workload| Address::from(workload.root().clone())).collect::<BTreeSet<_>>();
        if !joining.is_empty() && !owners.is_empty() {
            let completing = self.fleet(&state, Selection::Apps(&owners), async |fleet| Box::pin(fleet.complete_routes(&fleet.connectivity(&state))).await);
            let completed = Box::pin(completing).await;
            completed.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "an entrance does not carry every route yet"));
        }
        let leading = stream::iter(joining).then(async |machine| self.take_turn(&machine, Turn::Join).await.err());
        DeploymentError::all(leading.collect::<Vec<_>>().await.into_iter().flatten())
    }
}
