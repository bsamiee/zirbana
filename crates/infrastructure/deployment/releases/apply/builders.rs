use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use jiff::Timestamp;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind};
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::report::Plan;
use crate::plan::{Deployment, Purpose};
use crate::releases::Outcome;
use crate::state::Claim;
use crate::state::availability::Availability;
use crate::state::controllers::installed;
use crate::state::work::lifecycle::{MachineAddition, MachineChange, MachineOperation, OpenOperation};

// --- [TYPES] ---------------------------------------------------------------------------

struct Member<'run> {
    machine: &'run Machine,
    claim: Claim,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'project> Deployment<'project> {
    pub(super) async fn joining_builders(&self, plan: &Plan) -> Result<BTreeSet<&'project Id<{ Kind::MachinePool }>>, DeploymentError> {
        const UNREVIEWED: &str = "has no server yet, and an ordered one joins the mesh, which nobody reviewed. `apply` without a saved plan orders it, and a controller keeps it for the next plan";
        let declared = self.artifacts.builds.builders.declared_pools();
        let pools = declared.filter(|pool| plan.joining_builders().any(|joining| *joining == Address::from(*pool))).collect::<BTreeSet<_>>();
        match (pools.first(), self.assignment.review.purpose) {
            (Some(&pool), Purpose::Execute(_) | Purpose::Deliver(_)) => {
                let is_attended = installed(&self.assignment.partition().await?).await?;
                is_attended.then(BTreeSet::new).ok_or_else(|| refused(&pool.into(), UNREVIEWED))
            }
            _ => Ok(pools),
        }
    }

    pub(super) async fn building(&self, work: impl Future<Output = Result<Outcome, DeploymentError>>) -> Result<Outcome, DeploymentError> {
        let (operator, builders) = (&self.assignment.operator, &self.artifacts.builds.builders);
        let mut claims = Vec::new();
        let taking = async {
            let mut engines = BTreeMap::new();
            for pool in self.artifacts.builds.awaited_pools(&self.graph).into_keys() {
                let Member { machine, claim } = Member::take(operator, pool).await?;
                claims.push(claim);
                engines.insert(machine.id.name().clone(), operator.docker(machine, &operator.state().await?).await?);
            }
            drop(builders.members.set(engines));
            Ok(())
        };
        let worked = match Box::pin(taking).await {
            Ok(()) => work.await,
            Err(failure) => Err(failure),
        };
        match (worked, operator.return_builders(claims, builders.declared_pools().collect()).await) {
            (Ok(outcome), returned) => Ok(Outcome { failures: outcome.failures.into_iter().chain(returned.err()).collect(), ..outcome }),
            (Err(failure), Ok(())) => Err(failure),
            (Err(failure), Err(unreturned)) => Err(failure.cleanup(unreturned)),
        }
    }
}

impl Operator<'_> {
    pub(super) async fn order_builders(&self, pools: &BTreeSet<&Id<{ Kind::MachinePool }>>) -> Result<(), DeploymentError> {
        for pool in pools {
            Member::take(self, pool).await?.claim.finish(Ok::<_, DeploymentError>(())).await?;
        }
        Ok(())
    }

    pub(super) async fn return_builders(&self, claims: Vec<Claim>, pools: BTreeSet<&Id<{ Kind::MachinePool }>>) -> Result<(), DeploymentError> {
        let ending = Run::new("give back servers that build images", Timestamp::now()).over(&self.run.connections);
        let operator = self.with_run(&ending);
        let returning = async {
            let released = join_all(claims.into_iter().map(async |claim| claim.finish(Ok(())).await)).await;
            DeploymentError::all(released.into_iter().chain([operator.dismiss_builders(pools).await]).filter_map(Result::err))
        };
        tokio::select! {
            returned = Box::pin(returning) => returned,
            () = self.run.signalled() => Ok(()),
        }
    }

    async fn dismiss_builders(&self, pools: BTreeSet<&Id<{ Kind::MachinePool }>>) -> Result<(), DeploymentError> {
        if pools.is_empty() || installed(&self.partition().await?).await? {
            return Ok(());
        }
        let mut failures = Vec::new();
        for pool in self.environment.machine_pools.iter().filter(|pool| pools.contains(&pool.id)) {
            for machine in self.environment.pool_members(&pool.id) {
                failures.extend(self.dismiss_builder(machine, pool.min.into()).await.err());
            }
        }
        DeploymentError::all(failures)
    }

    async fn dismiss_builder(&self, machine: &Machine, least: usize) -> Result<(), DeploymentError> {
        let Some(claim) = self.hold_builder(machine).await? else { return Ok(()) };
        claim.finish(Ok::<_, DeploymentError>(())).await?;
        let state = self.state().await?;
        let standing = self.environment.machines.iter().filter(|member| member.pool == machine.pool && state.availability(member) == Availability::Active).count();
        let is_spare = state.availability(machine) == Availability::Active && standing > least && !state.needs(machine);
        match state.record(&Address::from(&machine.id).operation()).and_then(OpenOperation::of) {
            None if is_spare => self.change_machine(machine, Some(MachineChange::Retirement.into()), None).await,
            None => Ok(()),
            Some(OpenOperation { request, operation, .. }) => match operation {
                MachineOperation::Addition(MachineAddition::Build) if request.withdrawal.is_none() => self.return_machine(machine, "no deployment builds on it", None).await,
                MachineOperation::Addition(MachineAddition::Build) | MachineOperation::Change(MachineChange::Retirement) => self.change_machine(machine, None, None).await,
                MachineOperation::Addition(MachineAddition::Capacity) | MachineOperation::Loss(_) | MachineOperation::Change(_) => Ok(()),
            },
        }
    }

    async fn hold_builder(&self, machine: &Machine) -> Result<Option<Claim>, DeploymentError> {
        let holder = self.host.claimant(format_args!("build images on {}", machine.id));
        match self.store().await?.open(self.name(), Scope::write([&Address::from(&machine.id).operation()]), &holder).await {
            Err(StateFailure::Held { .. }) => Ok(None),
            opened => Ok(Some(opened?)),
        }
    }
}

impl<'run> Member<'run> {
    async fn take(operator: &Operator<'run>, pool: &Id<{ Kind::MachinePool }>) -> Result<Self, DeploymentError> {
        const PAUSE: Duration = Duration::from_secs(10);
        loop {
            let state = operator.state().await?;
            let members = operator.environment.pool_members(pool).map(|machine| (machine, state.availability(machine))).collect::<Vec<_>>();
            let ready = members.iter().filter(|(_, availability)| *availability == Availability::Active);
            let absent = members.iter().filter(|(_, availability)| *availability == Availability::Absent);
            let ordered = members.iter().filter(|(_, availability)| matches!(availability, Availability::Ordered { .. }));
            let mut expected = ready.chain(absent).chain(ordered).peekable();
            expected.peek().ok_or_else(|| refused(&pool.into(), "has no server that could build: each is lost, off or on its way out"))?;
            for (machine, availability) in expected {
                if *availability != Availability::Active {
                    operator.change_machine(machine, (*availability == Availability::Absent).then(|| MachineAddition::Build.into()), None).await?;
                }
                if let Some(member) = Self::hold(operator, machine).await? {
                    return Ok(member);
                }
            }
            tracing::info!(%pool, "waits for a server on which another deployment builds");
            operator.run.pause(PAUSE).await?;
        }
    }

    async fn hold(operator: &Operator<'_>, machine: &'run Machine) -> Result<Option<Self>, DeploymentError> {
        let Some(claim) = operator.hold_builder(machine).await? else { return Ok(None) };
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
