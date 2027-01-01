use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana_postgres::docker::{RecoveredServer, Successor};
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_provisioning::procedure::Next;
use zirbana_state::records::Fingerprint;

use super::{Cutover, Open, completed};
use crate::DeploymentError;
use crate::continuity::archiving::Turn;
use crate::operator::Operator;
use crate::services::RecordSource;
use crate::state::Snapshot;
use crate::state::record::Location;
use crate::state::work::continuity::{CompletedRestore, Data, DataChange, Restoration, RestoreStage, RestoredData, Write};
use crate::state::work::workloads::Purpose;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct ReturnedServer<'work> {
    pub(super) entry: &'work RestoredData,
    pub(super) instance: &'work Name,
    successor: &'work Successor,
}

impl ReturnedServer<'_> {
    pub(super) async fn advance(&self, operator: &Operator<'_>, state: &Snapshot, stage: &RestoreStage) -> Result<Next<RestoreStage, CompletedRestore>, DeploymentError> {
        let advancing = async |turn: Turn| {
            let working = operator.serve(RecordSource::Plan(state), self.instance, async |target| {
                let server = target.postgres()?;
                let working = async {
                    Ok::<_, DeploymentError>(if let RestoreStage::Ending(completed) = stage {
                        self.successor.archive(&server, &turn.archiving, &turn).await?;
                        Next::Complete(completed.clone())
                    } else {
                        self.successor.stage(&server, &turn.archiving).await?;
                        Next::Stage(RestoreStage::Loading { loaded: BTreeSet::from([0]) })
                    })
                };
                operator.run.settling(working, target.docker.finished()).await
            });
            working.await
        };
        operator.taking_turns(self.instance, advancing).await
    }
}

pub(crate) struct LastReturn {
    pub(crate) until: Timestamp,
    pub(crate) recovery: Recovery,
    pub(crate) timeline: u32,
    pub(crate) ended: Option<Timestamp>,
}

impl LastReturn {
    pub(crate) fn of(state: &Snapshot, instance: &Name) -> Option<Self> {
        let (open, directory) = (Open::<Restoration>::of(state), state.writer(instance).ok().and_then(|server| server.member.directory.as_deref()));
        let returning = open.iter().filter_map(|open| Some((open.work, open.stage.written()?, None)));
        let returned = completed(state).map(|(ended, work, completed)| (work, &completed.writes, Some(ended)));
        let returns = returning.chain(returned).filter_map(|(work, writes, ended)| Some((work.server()?, recovered(writes)?, ended)));
        let is_current = |server: &ReturnedServer<'_>, ended: Option<Timestamp>| ended.is_none() || directory.is_some_and(|directory| server.successor.directory() == directory);
        let last = returns.into_iter().find(|(server, _, ended)| server.instance == instance && is_current(server, *ended));
        let (ReturnedServer { successor, .. }, RecoveredServer { end, .. }, ended) = last?;
        let recovery = successor.recovery().clone();
        Some(Self { until: recovery.holds_until(end), recovery, timeline: end.timeline, ended })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Restoration {
    pub(super) fn server(&self) -> Option<ReturnedServer<'_>> {
        self.entries.iter().find_map(|entry| match (&entry.data, &entry.change) {
            (Data::Server(instance), DataChange::Server { successor }) => Some(ReturnedServer { entry, instance, successor }),
            _ => None,
        })
    }

    pub(super) fn unclaimed(&self, stage: &RestoreStage, state: &Snapshot) -> Option<ReturnedServer<'_>> {
        let is_due = match stage {
            RestoreStage::Loading { loaded } => loaded.is_empty(),
            RestoreStage::Ending(completed) => completed.withdrawn.is_none(),
            RestoreStage::Reserving | RestoreStage::Pausing(_) | RestoreStage::Sealing(_) | RestoreStage::Exchanging { .. } | RestoreStage::Resuming { .. } | RestoreStage::Activating { .. } => false,
        };
        self.server().filter(|server| is_due && !server.entry.is_gone(state))
    }
}

impl Cutover<'_> {
    pub(super) async fn direct(&self, &ReturnedServer { entry, instance, successor }: &ReturnedServer<'_>, recovered: &RecoveredServer) -> Result<(), DeploymentError> {
        let returned = Fingerprint::of(&self.work.id)?;
        let directing = self.machines.claimed.claim.update(|draft| {
            let address = draft.services.address(instance);
            let member = draft.services.instances.get_mut(instance).and_then(|held| held.members.get_mut(&Location::from(entry.machine())));
            member.into_iter().for_each(|member| member.directory = Some(successor.directory()));
            draft.writers.get_mut(&address).into_iter().for_each(|replication| (replication.timeline, replication.quorum) = (recovered.end.timeline, None));
            let runs = draft.last_runs.iter_mut().filter(|(task, _)| self.writers.owners.iter().any(|owner| owner.contains(task)));
            runs.filter_map(|(_, run)| if let Purpose::Release { data, .. } = &mut run.purpose { Some(data) } else { None }).for_each(|data| *data = returned);
        });
        Ok(directing.await?)
    }
}

pub(super) fn recovered(writes: &BTreeMap<usize, Write>) -> Option<&RecoveredServer> { writes.values().find_map(|write| write.proof()?.try_as_server_ref()).map(|server| &**server) }
