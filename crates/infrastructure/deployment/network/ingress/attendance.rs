use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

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
use crate::state::work::routes::{Entrance, WithdrawalCause};

// --- [TYPES] ---------------------------------------------------------------------------

type Visits = BTreeMap<Address, Contact<Id<{ Kind::Machine }>, Address>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn attend_entrances(&self) -> Result<(), DeploymentError> {
        let ended = tokio::join!(Box::pin(self.review_entrances()), Box::pin(self.renew_certificates()), Box::pin(self.advance_zone_moves()));
        DeploymentError::collected(<[_; 3]>::from(ended))
    }

    async fn review_entrances(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if state.is_stopped() {
            return Ok(());
        }
        let Contacts { roster, routes, .. } = self.run.bounded(async || self.contacts().await).await?;
        let visits = visited(routes);
        let judged = Box::pin(self.withdraw_unserving(&state, &visits, roster.at)).await;
        let due = state.withdrawn().filter(|(machine, _)| !is_changing(&state, machine)).filter_map(|(machine, withdrawal)| {
            let is_over = state.may_return(&machine) && withdrawal.is_over(visits.get(&Address::from(&machine)));
            (is_over || state.entrance(&machine)?.occupancy(Timestamp::now()).is_some()).then_some((machine, is_over))
        });
        let following = stream::iter(due).then(async |(machine, is_over)| {
            let following = async |entrances: &Entrances<'_>| if is_over { Box::pin(entrances.resume(&machine)).await } else { Box::pin(entrances.depart(&machine)).await };
            self.attended(&machine, following).await.err()
        });
        let failed = following.collect::<Vec<_>>().await;
        let admitted = Box::pin(self.admit_entrances()).await;
        DeploymentError::all(failed.into_iter().chain([judged.err(), admitted.err()]).flatten())
    }

    pub(in crate::network) async fn attended(&self, machine: &Id<{ Kind::Machine }>, work: impl AsyncFnOnce(&Entrances<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let scope = Scope::write([Address::from(machine).child(Segment::Ingress).operation()]);
        let attending = self.claimed(scope, format!("look after the entrance of {machine}"), async |claimed| {
            let waiting = DeploymentError::waited(work(&Entrances::new(claimed)).await)?;
            waiting.into_iter().for_each(|reason| tracing::info!(%machine, %reason, "its entrance waits"));
            Ok(())
        });
        Box::pin(attending).await.map_err(|error| error.at(machine))
    }
}

fn is_changing(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool { state.target(machine.name()).is_changing() }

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

    // --- [SERVICE]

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
            let leaving = async |entrances: &Entrances<'_>| {
                let state = entrances.claim.current().await?;
                let Some(cause) = Box::pin(entrances.unserved(&state, machine, losses.get(&Address::from(machine)))).await else { return Ok(()) };
                Box::pin(entrances.leave(machine, cause)).await
            };
            self.attended(machine, leaving).await.err()
        });
        DeploymentError::all(leaving.collect::<Vec<_>>().await.into_iter().flatten())
    }

    async fn admit_entrances(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let declared = self.environment.ingress.iter().flat_map(Ingress::machines).collect::<BTreeSet<_>>();
        if state.entered().any(|(machine, _)| !declared.contains(&machine)) {
            return Ok(());
        }
        let is_outdated = !state.outdated_names()?.is_empty();
        let is_joining =
            |(machine, entrance): &(Id<{ Kind::Machine }>, &Entrance)| !is_changing(&state, machine) && (is_outdated || !entrance.unconnected.is_empty() || !state.lacking(machine).is_empty());
        let joining = state.serving().filter(is_joining).map(|(machine, _)| machine).collect_vec();
        let owners = state.incomplete().iter().map(Address::owner).collect::<BTreeSet<_>>();
        if !joining.is_empty() && !owners.is_empty() {
            let completing = self.fleet(&state, Selection::Apps(&owners), async |fleet| Box::pin(fleet.complete_routes(&fleet.connectivity(&state))).await);
            let completed = Box::pin(completing).await;
            completed.unwrap_or_else(|error| tracing::warn!(%error, "an entrance does not carry every route yet"));
        }
        let leading = stream::iter(joining).then(async |machine| self.attended(&machine, async |entrances| Box::pin(entrances.readmit(&machine)).await).await.err());
        DeploymentError::all(leading.collect::<Vec<_>>().await.into_iter().flatten())
    }
}
