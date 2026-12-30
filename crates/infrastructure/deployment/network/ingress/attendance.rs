use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Ingress;
use zirbana_docker::{Docker, Project};
use zirbana_monitoring::contact::{Contact, StoreTime};
use zirbana_monitoring::loss::{Loss, judge};
use zirbana_state::Scope;

use super::publications::{Unserved, seen};
use super::{Entrances, LOADS_WITHIN, complete, moves, running_proxy};
use crate::DeploymentError;
use crate::application::runtime::Platform;
use crate::definition::target;
use crate::host::{Host, Run};
use crate::network::certificates;
use crate::observation::{Contacts, contacts};
use crate::operator::Operator;
use crate::releases::machines::recovery::confirmed;
use crate::releases::standing::{Selection, Standing};
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::work::routes::WithdrawalCause;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let ended = tokio::join!(Box::pin(attend(run, &operator, named)), Box::pin(certificates::renew(run, &operator, named)), Box::pin(moves::tick(run, &operator, named)));
    DeploymentError::all(<[_; 3]>::from(ended).into_iter().filter_map(Result::err))
}

async fn attend(run: &Run, operator: &Operator<'_>, named: &Environment) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    if state.is_stopped() {
        return Ok(());
    }
    let Contacts { roster, routes, .. } = run.bounded(async || contacts(operator, named).await).await?;
    let (visits, now) = (visited(routes), Timestamp::now());
    let judged = Box::pin(withdraw(run, operator, named, &state, (&visits, roster.at))).await;
    let withdrawn = state.withdrawn().filter(|(machine, _)| !is_changing(&state, machine)).map(|(machine, withdrawal)| {
        let returns = state.may_return(&machine) && withdrawal.is_over(visits.get(&Address::from(&machine)));
        (machine, returns)
    });
    let is_due = |(machine, returns): &(Id<{ Kind::Machine }>, bool)| *returns || state.entrance(machine).is_some_and(|entrance| entrance.occupancy(now).is_some());
    let turns = stream::iter(withdrawn.filter(is_due)).then(async |(machine, returns)| match Box::pin(advance(run, operator, named, (&machine, returns))).await {
        Ok(is_back) => Ok(is_back.then_some(machine)),
        Err(error) => Err(error.at(&machine)),
    });
    let (returned, failed): (Vec<_>, Vec<_>) = turns.collect::<Vec<_>>().await.into_iter().partition_result();
    let admitted = Box::pin(admit(run, operator, named, &returned.into_iter().flatten().collect())).await;
    DeploymentError::all(failed.into_iter().chain([judged.err(), admitted.err()].into_iter().flatten()))
}

fn is_changing(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool { state.in_transition(machine.name()).is_some() }

fn scope(machine: &Id<{ Kind::Machine }>) -> Scope { Scope::write([Address::from(machine).child(Segment::Ingress).operation()]) }

// --- [EVIDENCE]

fn visited(routes: BTreeMap<Address, Contact<Id<{ Kind::Machine }>, Address>>) -> BTreeMap<Address, Contact<Id<{ Kind::Machine }>, Address>> {
    let visits = routes.into_iter().filter_map(|(route, seen)| Some((route.parent()?, seen)));
    let together = visits.into_grouping_map().reduce(|known, _, next| match (&known, &next) {
        (Contact::Reachable { at, .. }, Contact::Reachable { at: later, .. }) if later > at => next,
        (Contact::Reachable { .. }, _) | (Contact::Silent { .. }, Contact::Unknown { .. }) => known,
        (_, Contact::Reachable { .. }) | (Contact::Unknown { .. }, _) => next,
        (&Contact::Silent { since, observers, of }, &Contact::Silent { since: later, observers: others, .. }) => Contact::Silent { since: since.max(later), observers: observers.min(others), of },
    });
    together.into_iter().collect()
}

pub(super) async fn look(docker: &Docker, project: &Project) -> Result<(), Unserved> {
    let proxy = running_proxy(docker, project).await.map_err(Unserved::Unreached)?;
    let proxy = proxy.ok_or_else(|| Unserved::Unserving("no proxy runs on its machine".to_owned()))?;
    match proxy.answering(LOADS_WITHIN).await {
        Ok(_) => Ok(()),
        Err(failure) => Err(seen(&proxy, &failure).await),
    }
}

async fn unserved(operator: &Operator<'_>, named: &Environment, state: &Snapshot, machine: &Id<{ Kind::Machine }>, loss: Option<&Loss>) -> Option<WithdrawalCause> {
    let connections = operator.connections(named);
    let declared = connections.declared(machine, state)?;
    let looked = match connections.docker(declared, state).await {
        Ok(docker) => look(&docker, connections.project).await,
        Err(error) => Err(Unserved::Unreached(error)),
    };
    match (looked, loss) {
        (Err(Unserved::Unserving(evidence)), _) => Some(WithdrawalCause::Unserving { evidence }),
        (Ok(()) | Err(Unserved::Unreached(_)), Some(Loss { since, observers, of })) =>
            Some(WithdrawalCause::Unreached { evidence: format!("{observers} of {of} controllers get no answer there since {since}") }),
        (Err(Unserved::Unreached(error)), None) => {
            tracing::debug!(%machine, error = %Report::new(error), "nobody knows whether its entrance serves");
            let confirmed = confirmed(operator, named, state, declared).await.unwrap_or_else(|error| {
                tracing::debug!(%machine, error = %Report::new(error), "its supplier did not say how it is");
                None
            });
            confirmed.map(|evidence| WithdrawalCause::Unserving { evidence })
        }
        (Ok(()), None) => None,
    }
}

// --- [TURNS]

async fn withdraw(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    state: &Snapshot,
    (visits, at): (&BTreeMap<Address, Contact<Id<{ Kind::Machine }>, Address>>, StoreTime),
) -> Result<(), DeploymentError> {
    let serving = state.serving_machines().collect::<BTreeSet<_>>();
    if serving.len() < 2 {
        return Ok(());
    }
    let watched = serving.iter().map(Address::from).filter_map(|machine| visits.get_key_value(&machine).map(|(machine, seen)| (machine.clone(), seen.clone()))).collect();
    let losses = judge(|_| false, Duration::ZERO, &watched, at).into_iter().filter_map(|(machine, verdict)| Some((machine, verdict.ok()?))).collect::<BTreeMap<_, _>>();
    let is_doubtful =
        |machine: &&Id<{ Kind::Machine }>| !is_changing(state, machine) && !matches!(visits.get(&Address::from(*machine)), Some(Contact::Reachable { missed_by, .. }) if missed_by.is_empty());
    let looking = serving.iter().filter(is_doubtful).map(async |machine| unserved(operator, named, state, machine, losses.get(&Address::from(machine))).await.map(|_| machine));
    let failing = join_all(looking).await.into_iter().flatten().collect::<BTreeSet<_>>();
    let leaving = stream::iter(failing.iter().filter(|_| failing.len() < serving.len())).then(async |&machine| {
        let connections = operator.connections(named);
        let leaving = operator.claimed(run, scope(machine), format!("take the entrance of {machine} out of service"), async |claim| {
            let state = claim.current().await?;
            let Some(cause) = Box::pin(unserved(operator, named, &state, machine, losses.get(&Address::from(machine)))).await else { return Ok(()) };
            let departure = Box::pin(Entrances::new(&connections, claim).leave(machine, cause)).await?;
            departure.iter().for_each(|departure| tracing::warn!(%machine, %departure, "its entrance was taken out, and the others go on"));
            Ok(())
        });
        Box::pin(leaving).await.err().map(|error| error.at(machine))
    });
    DeploymentError::all(leaving.collect::<Vec<_>>().await.into_iter().flatten())
}

async fn advance(run: &Run, operator: &Operator<'_>, named: &Environment, (machine, returns): (&Id<{ Kind::Machine }>, bool)) -> Result<bool, DeploymentError> {
    let connections = operator.connections(named);
    let advancing = operator.claimed(run, scope(machine), format!("look after the entrance of {machine}"), async |claim| {
        let entrances = Entrances::new(&connections, claim);
        let is_back = returns && Box::pin(entrances.resume(machine)).await?;
        if !is_back && let Some(departure) = Box::pin(entrances.depart(machine)).await?.filter(|departure| departure.occupancy.is_some()) {
            tracing::info!(%machine, %departure, "its entrance is out of service");
        }
        Ok(is_back)
    });
    advancing.await
}

async fn admit(run: &Run, operator: &Operator<'_>, named: &Environment, returned: &BTreeSet<Id<{ Kind::Machine }>>) -> Result<(), DeploymentError> {
    let (state, connections) = (run.bounded(async || operator.state().await).await?, operator.connections(named));
    let declared = named.ingress.iter().flat_map(Ingress::machines).collect::<BTreeSet<_>>();
    if state.entered().any(|(machine, _)| !declared.contains(&machine)) {
        return Ok(());
    }
    let is_outdated = !state.outdated_names()?.is_empty();
    let is_unconnected = |machine: &Id<{ Kind::Machine }>| state.entrance(machine).is_some_and(|entrance| !entrance.unconnected.is_empty());
    let is_joining = |machine: &Id<{ Kind::Machine }>| is_outdated || returned.contains(machine) || is_unconnected(machine) || !state.lacking(machine).is_empty();
    let joining = state.serving_machines().filter(|machine| !is_changing(&state, machine) && is_joining(machine)).collect::<Vec<_>>();
    let owners = state.incomplete().iter().map(|workload| Address::from(workload.root().clone())).collect::<BTreeSet<_>>();
    if !joining.is_empty() && !owners.is_empty() {
        let completing =
            Standing::during(run, operator, &state, Selection::Apps(&owners), async |operator, standing| Box::pin(complete(run, operator, None, &standing.connectivity(&state), |_| true)).await);
        let completed = Box::pin(completing).await;
        completed.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "an entrance does not carry every route yet"));
    }
    let leading = stream::iter(joining).then(async |machine| {
        let leading =
            operator.claimed(run, scope(&machine), format!("lead visitors to the entrance of {machine}"), async |claim| Box::pin(Entrances::new(&connections, claim).readmit(&machine)).await);
        match Box::pin(leading).await {
            Ok(Vacancy::Ready) => None,
            Ok(Vacancy::Waiting { reason }) => {
                tracing::info!(%machine, reason, "visitors are not led to its entrance everywhere yet");
                None
            }
            Err(error) => Some(error.at(&machine)),
        }
    });
    DeploymentError::all(leading.collect::<Vec<_>>().await.into_iter().flatten())
}
