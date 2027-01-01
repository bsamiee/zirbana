use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::Itertools;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind};
use zirbana_state::{Scope, unless_held};

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::plan::report::Plan;
use crate::plan::{Deployment, Extent, Purpose};
use crate::releases::Outcome;
use crate::releases::machines::MachineRequest;
use crate::state::Claim;
use crate::state::availability::Availability;
use crate::state::controllers::installed;
use crate::state::work::lifecycle::{MachineAddition, MachineChange, MachineOperation, OpenOperation};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'project> Deployment<'project> {
    pub(super) async fn joining_builders(&self, plan: &Plan) -> Result<BTreeSet<&'project Id<{ Kind::MachinePool }>>, DeploymentError> {
        const UNREVIEWED: &str = "has no server yet, and an ordered one joins the mesh, which nobody reviewed. `apply` without a saved plan orders it, and a controller keeps it for the next plan";
        let declared = self.assignment.artifacts.builds.builders.declared_pools();
        let pools = declared.filter(|pool| plan.joining_builders().any(|joining| *joining == Address::from(*pool))).collect::<BTreeSet<_>>();
        let is_reviewed = matches!(self.assignment.review.extent, Extent::Apps(Purpose::Execute(_) | Purpose::Deliver));
        let Some(&pool) = pools.first().filter(|_| is_reviewed) else { return Ok(pools) };
        installed(&self.assignment.partition().await?).await?.then(BTreeSet::new).ok_or_else(|| refused(&pool.into(), UNREVIEWED))
    }

    pub(super) async fn building(&self, work: impl Future<Output = Result<Outcome, DeploymentError>>) -> Result<Outcome, DeploymentError> {
        let (operator, builders) = (&self.assignment.operator, &self.assignment.artifacts.builds.builders);
        let mut claims = Vec::new();
        let working = async {
            let mut engines = BTreeMap::new();
            for pool in self.assignment.artifacts.builds.awaited_pools(&self.graph).into_keys() {
                let (machine, claim) = operator.take_builder(pool).await?;
                claims.push(claim);
                engines.insert(machine.id.name().clone(), operator.docker(machine, &operator.state().await?).await?);
            }
            drop(builders.members.set(engines));
            work.await
        };
        let worked = Box::pin(working).await;
        let returned = operator.return_builders(claims, builders.declared_pools().collect()).await;
        match worked {
            Ok(outcome) => Ok(Outcome { failures: outcome.failures.into_iter().chain(returned.err()).collect(), ..outcome }),
            failed => DeploymentError::cleaned(failed, returned),
        }
    }
}

impl<'run> Operator<'run> {
    pub(super) async fn return_builders(&self, claims: Vec<Claim>, pools: BTreeSet<&Id<{ Kind::MachinePool }>>) -> Result<(), DeploymentError> {
        let ending = Run::new("give back servers that build images").over(&self.run.connections);
        let operator = self.with_run(&ending);
        let returning = async {
            let released = join_all(claims.into_iter().map(async |claim| claim.finish(Ok(())).await)).await;
            DeploymentError::collected(released.into_iter().chain([operator.dismiss_builders(pools).await]))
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
        let declared = self.environment.machine_pools.iter().filter(|pool| pools.contains(&pool.id));
        let members = declared.flat_map(|pool| self.environment.pool_members(&pool.id).map(move |machine| (machine, usize::from(pool.min))));
        let dismissing = members.map(async |(machine, least)| {
            let Some(claim) = self.hold_builder(machine).await? else { return Ok(()) };
            claim.finish(Ok(())).await?;
            let state = self.state().await?;
            let standing = self.environment.machines.iter().filter(|member| member.pool == machine.pool && state.target(*member).availability == Availability::Active).count();
            let is_spare = state.target(machine).availability == Availability::Active && standing > least && !state.needs(machine);
            let request = match state.machine_operation(machine.id.name()) {
                None if is_spare => MachineChange::Retirement.into(),
                Some(OpenOperation { request, operation: MachineOperation::Addition(MachineAddition::Build), .. }) if request.withdrawal().is_none() =>
                    MachineRequest::Withdrawal("no deployment builds on it".to_owned()),
                Some(OpenOperation { operation: MachineOperation::Addition(MachineAddition::Build) | MachineOperation::Change(MachineChange::Retirement), .. }) => MachineRequest::Continuation,
                None | Some(OpenOperation { operation: MachineOperation::Addition(MachineAddition::Capacity) | MachineOperation::Loss(_) | MachineOperation::Change(_), .. }) => return Ok(()),
            };
            self.change_machine(machine, request).await
        });
        DeploymentError::in_turn(dismissing).await
    }

    async fn hold_builder(&self, machine: &Machine) -> Result<Option<Claim>, DeploymentError> {
        let holder = self.run.claimant(format_args!("build images on {}", machine.id));
        Ok(unless_held(self.store().await?.open(self.name(), Scope::write([&Address::from(&machine.id).operation()]), &holder).await)?)
    }

    pub(super) async fn take_builder(&self, pool: &Id<{ Kind::MachinePool }>) -> Result<(&'run Machine, Claim), DeploymentError> {
        const PAUSE: Duration = Duration::from_secs(10);
        loop {
            let state = self.state().await?;
            let members = self.environment.pool_members(pool).filter_map(|machine| match state.target(machine).availability {
                Availability::Active => Some((machine, None)),
                Availability::Absent => Some((machine, Some(MachineRequest::from(MachineAddition::Build)))),
                Availability::Ordered { .. } => Some((machine, Some(MachineRequest::Continuation))),
                Availability::Cordoned { .. } | Availability::Returning { .. } | Availability::Off { .. } | Availability::Lost { .. } => None,
            });
            let mut expected = members.sorted_by_key(|(_, request)| request.as_ref().map(|request| matches!(request, MachineRequest::Continuation))).peekable();
            expected.peek().ok_or_else(|| refused(&pool.into(), "has no server that could build: each is lost, off or on its way out"))?;
            for (machine, request) in expected {
                if let Some(request) = request {
                    self.change_machine(machine, request).await?;
                }
                let Some(claim) = self.hold_builder(machine).await? else { continue };
                let occupying = async {
                    let is_ready = claim.current().await?.target(machine).availability == Availability::Active;
                    claim.update(|state| state.conditions.get_mut(&machine.id).into_iter().for_each(|condition| condition.idle_since = None)).await?;
                    Ok(is_ready)
                };
                match occupying.await {
                    Ok(true) => return Ok((machine, claim)),
                    ended => claim.finish(ended.map(drop)).await?,
                }
            }
            tracing::info!(%pool, "waits for a server on which another deployment builds");
            self.run.pause(PAUSE).await?;
        }
    }
}
