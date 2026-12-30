use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use jiff::Timestamp;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Machine, MachinePool};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::Docker;
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::controller::scaling::is_needed;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::report::Plan;
use crate::plan::{Deployment, Planner, Review};
use crate::releases::machines::{changes, proceed};
use crate::state::Claim;
use crate::state::availability::Availability;
use crate::state::controllers::installed;
use crate::state::work::Work;
use crate::state::work::lifecycle::{MachineAddition, MachineChange};

// --- [TYPES] ---------------------------------------------------------------------------

struct Member<'run> {
    machine: &'run Machine,
    claim: Claim,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDERS]

pub(super) async fn joining<'project>(plan: &Plan, deployment: &Deployment<'project>) -> Result<BTreeSet<&'project Id<{ Kind::MachinePool }>>, DeploymentError> {
    const UNREVIEWED: &str = "has no server yet, and an ordered one joins the mesh, which nobody reviewed. `apply` without a saved plan orders it, and a controller keeps it for the next plan";
    let Planner { operator, review, .. } = &deployment.assignment.planner;
    let declared = deployment.artifacts.builds.builders.declared_pools();
    let pools = declared.filter(|pool| plan.joining_builders().any(|joining| *joining == Address::from(*pool))).collect::<BTreeSet<_>>();
    match (pools.first(), review) {
        (Some(&pool), Review::Execute(_) | Review::Delivery { .. }) => {
            let is_attended = installed(&operator.store().await?.environment(&operator.name())).await?;
            is_attended.then(BTreeSet::new).ok_or_else(|| refused(&pool.into(), UNREVIEWED))
        }
        _ => Ok(pools),
    }
}

pub(super) async fn order(run: &Run, operator: &Operator<'_>, named: &Environment, pools: &BTreeSet<&Id<{ Kind::MachinePool }>>) -> Result<(), DeploymentError> {
    for pool in pools {
        Member::take(run, operator, named, pool).await?.claim.finish(Ok(())).await?;
    }
    Ok(())
}

pub(super) async fn kept<T>(run: &Run, operator: &Operator<'_>, named: &Environment, pools: BTreeSet<&Id<{ Kind::MachinePool }>>, planned: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    if planned.is_ok() {
        return planned;
    }
    let ending = Run::new("give back what no plan builds on", Timestamp::now()).over(&run.connections);
    let returned = tokio::select! {
        returned = Box::pin(give_back(&ending, operator, named, pools)) => returned,
        () = run.signalled() => Ok(()),
    };
    DeploymentError::cleaned(planned, returned)
}

// --- [BUILDS]

pub(super) async fn building<T>(
    run: &Run,
    deployment: &Deployment<'_>,
    pools: BTreeSet<&Id<{ Kind::MachinePool }>>,
    work: impl Future<Output = Result<T, DeploymentError>>,
) -> (Result<T, DeploymentError>, Result<(), DeploymentError>) {
    let Planner { operator, named, .. } = &deployment.assignment.planner;
    let builders = &deployment.artifacts.builds.builders;
    let mut members = Vec::new();
    let taking = async {
        let mut engines = BTreeMap::<Name, Docker>::new();
        for pool in pools {
            let member = Member::take(run, operator, named, pool).await?;
            let machine = member.machine;
            members.push(member);
            engines.insert(machine.id.name().clone(), operator.connections(named).docker(machine, &operator.state().await?).await?);
        }
        drop(builders.members.set(engines));
        Ok::<_, DeploymentError>(())
    };
    let worked = match Box::pin(taking).await {
        Ok(()) => work.await,
        Err(failure) => Err(failure),
    };
    let ending = Run::new("give back what built the images", Timestamp::now()).over(&run.connections);
    let returning = async {
        let released = join_all(members.into_iter().map(async |Member { claim, .. }| claim.finish(Ok(())).await)).await;
        DeploymentError::all(released.into_iter().chain([give_back(&ending, operator, named, builders.declared_pools().collect()).await]).filter_map(Result::err))
    };
    let returned = tokio::select! {
        returned = Box::pin(returning) => returned,
        () = run.signalled() => Ok(()),
    };
    (worked, returned)
}

impl<'run> Member<'run> {
    async fn take(run: &Run, operator: &Operator<'_>, named: &'run Environment, pool: &Id<{ Kind::MachinePool }>) -> Result<Self, DeploymentError> {
        const PAUSE: Duration = Duration::from_secs(10);
        loop {
            let state = operator.state().await?;
            let members = named.machines.iter().filter(|machine| machine.pool.as_ref() == Some(pool)).map(|machine| (machine, state.availability(machine))).collect::<Vec<_>>();
            let ready = members.iter().filter(|(_, availability)| *availability == Availability::Active);
            let absent = members.iter().filter(|(_, availability)| *availability == Availability::Absent);
            let ordered = members.iter().filter(|(_, availability)| matches!(availability, Availability::Ordered { .. }));
            let mut expected = ready.chain(absent).chain(ordered).peekable();
            expected.peek().ok_or_else(|| refused(&pool.into(), "has no server that could build: each is lost, off or on its way out"))?;
            for (machine, availability) in expected {
                let work = (*availability == Availability::Absent).then(|| MachineAddition::Build { run: Uuid::now_v7() }.into());
                if *availability != Availability::Active {
                    proceed(run, operator, machine, work, None).await?;
                }
                if let Some(member) = Self::hold(operator, machine).await? {
                    return Ok(member);
                }
            }
            tracing::info!(%pool, "waits for a server on which another deployment builds");
            run.bounded(async || {
                sleep(PAUSE).await;
                Ok::<_, DeploymentError>(())
            })
            .await?;
        }
    }

    async fn hold(operator: &Operator<'_>, machine: &'run Machine) -> Result<Option<Self>, DeploymentError> {
        let Some(claim) = claim(operator, machine).await? else { return Ok(None) };
        let taking = async {
            let is_ready = claim.current().await?.availability(machine) == Availability::Active;
            let taking = claim.update(|state| {
                state.conditions.entry(machine.id.clone()).and_modify(|condition| condition.idle_since = None);
                Ok::<_, DeploymentError>(is_ready)
            });
            taking.await
        };
        match taking.await {
            Ok(true) => Ok(Some(Self { machine, claim })),
            Ok(false) => claim.finish(Ok(None)).await,
            Err(failure) => claim.finish(Err(failure)).await,
        }
    }
}

async fn claim(operator: &Operator<'_>, machine: &Machine) -> Result<Option<Claim>, DeploymentError> {
    let holder = operator.host.claimant(format_args!("build images on {}", machine.id));
    match operator.store().await?.open(&operator.name(), Scope::write([&Address::from(&machine.id).operation()]), &holder).await {
        Err(StateFailure::Held { .. }) => Ok(None),
        opened => Ok(Some(opened?)),
    }
}

async fn give_back(run: &Run, operator: &Operator<'_>, named: &Environment, pools: BTreeSet<&Id<{ Kind::MachinePool }>>) -> Result<(), DeploymentError> {
    if pools.is_empty() || installed(&operator.store().await?.environment(&operator.name())).await? {
        return Ok(());
    }
    let mut failures = Vec::new();
    for pool in named.machine_pools.iter().filter(|pool| pools.contains(&pool.id)) {
        for machine in named.machines.iter().filter(|machine| machine.pool.as_ref() == Some(&pool.id)) {
            failures.extend(dismiss(run, operator, named, (pool, machine)).await.err());
        }
    }
    DeploymentError::all(failures)
}

async fn dismiss(run: &Run, operator: &Operator<'_>, named: &Environment, (pool, machine): (&MachinePool, &Machine)) -> Result<(), DeploymentError> {
    let Some(claim) = claim(operator, machine).await? else { return Ok(()) };
    claim.finish(Ok(())).await?;
    let state = operator.state().await?;
    let open = state.record(&Address::from(&machine.id).operation()).and_then(Record::open).map(|open| (&open.work, open.withdrawal.is_some()));
    let standing = named.machines.iter().filter(|member| member.pool == machine.pool && state.availability(member) == Availability::Active).count();
    let is_spare = state.availability(machine) == Availability::Active && standing > usize::from(pool.min) && !is_needed(&state, machine);
    match open {
        Some((Work::MachineAddition(MachineAddition::Build { .. }), false)) => changes::withdraw(run, operator, machine, "no deployment builds on it", None).await,
        Some((Work::MachineAddition(MachineAddition::Build { .. }) | Work::MachineChange(MachineChange::Retirement), _)) => proceed(run, operator, machine, None, None).await,
        None if is_spare => proceed(run, operator, machine, Some(MachineChange::Retirement.into()), None).await,
        Some(_) | None => Ok(()),
    }
}
