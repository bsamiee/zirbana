use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use itertools::Itertools;
use sqlx::PgConnection;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::homes::Transfer;
use zirbana_jobs::postgres::moves::{Blocker, Home, Move, Obstacle, Preview, Progress};
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Delivery, Instance};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Next, Until};

use super::exchange::{MessageExchange, hindrance, located, messaging, stored};
use super::{discard_empty, session};
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::{Administration, RecordSource};
use crate::state::Claim;
use crate::state::work::continuity::Database;
use crate::state::work::databases::MoveStage;
use crate::state::work::observed::Observed;
use crate::state::work::{Infrastructure, Receipt};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

struct Relocation<'run, 'project> {
    operator: &'run Operator<'project>,
    run: &'run Run,
    claim: &'run Claim,
    address: &'run Address,
    definition: QueueDefinition<QueueStorage>,
    home: Database,
}

impl Relocation<'_, '_> {
    // --- [STAGES]

    async fn advance(&self, stage: MoveStage) -> Result<Next<MoveStage, ()>, DeploymentError> {
        let state = self.claim.state();
        let exchange = MessageExchange::read(self.operator, self.run, iter::empty::<&Instance<()>>(), (&state, self.claim.into()), |_| true).await;
        let readings = exchange.readings();
        let transfer = readings.transfer(&self.definition.name, &self.home);
        let reason = hindrance(self.address, &transfer);
        let (from, to, senders) = match (transfer, stage) {
            (Transfer::Settled, _) | (Transfer::New, MoveStage::Moving) => return self.define().await.map(Next::Complete),
            (Transfer::Move { from, .. }, MoveStage::GivingUp { reason }) => {
                self.upgrade(&exchange, [from, &self.home]).await?;
                return Ok(self.give_up([from, &self.home]).await?.map_or(Next::Stage(MoveStage::Moving), |_| Next::Undone { reason }));
            }
            (Transfer::New | Transfer::Unfinished { .. } | Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. }, MoveStage::GivingUp { reason }) =>
                return Ok(Next::Undone { reason }),
            (Transfer::Move { from, senders }, MoveStage::Moving) => (from, &self.home, senders),
            (Transfer::Unfinished { from, to, senders }, MoveStage::Moving) => {
                self.upgrade(&exchange, [from, to]).await?;
                match self.give_up([from, to]).await? {
                    Some(true) => return Ok(Next::Stage(MoveStage::Moving)),
                    Some(false) => return Err(refused(self.address, format!("is on its way from {from} to {to}, and neither of them can end that move"))),
                    None => (from, to, senders),
                }
            }
            (Transfer::Withheld { unread }, _) => {
                let unread = unread.iter().format(" and ");
                return Err(DeploymentError::reported(FailureClass::Unavailable, format!("{} waits for {unread}, which did not answer and may store it", self.address)));
            }
            (Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. }, MoveStage::Moving) => return Err(refused(self.address, reason.unwrap_or_default())),
        };
        self.upgrade(&exchange, senders.iter().copied().chain([from, to])).await?;
        Ok(match self.relocate([from, to], &senders).await? {
            None => Next::Stage(MoveStage::Moving),
            Some(blocker) => Next::Wait { stage: MoveStage::Moving, until: Until::After(Duration::ZERO), reason: waiting(&blocker) },
        })
    }

    async fn relocate(&self, ends: [&Database; 2], senders: &[&Database]) -> Result<Option<Blocker>, DeploymentError> {
        self.between(ends, async |moving| match moving.run(TURN).await? {
            Progress::Waiting(blocker) => Ok(Some(blocker)),
            Progress::Arrived(mut arrival) => {
                for sender in senders {
                    let schema = Schema::default();
                    let redirected = self.connected(sender, async |connection| Ok(arrival.redirect(Home { connection, schema: &schema }).await?)).await;
                    if let Err(failure) = redirected {
                        tracing::warn!(queue = %self.address, %sender, error = %Report::new(failure), "a sender did not follow its queue yet, and does so by its relay");
                    }
                }
                arrival.open().await?;
                Ok(None)
            }
        })
        .await
    }

    async fn give_up(&self, ends: [&Database; 2]) -> Result<Option<bool>, DeploymentError> {
        match self.between(ends, async |moving| Ok(moving.give_up().await?)).await {
            Ok(is_undone) => Ok(Some(is_undone)),
            Err(failure) if matches!(failure.find(), Some(JobsError::MoveRefused { obstacle: Obstacle::Arrived, .. })) => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    async fn define(&self) -> Result<(), DeploymentError> {
        let QueueDefinition { name, address, senders, location } = self.definition.clone();
        let definition = QueueDefinition { name, address, senders, location: QueueLocation::Local(location) };
        self.connected(&self.home, async |connection| Ok(Schema::default().define(connection, &definition).await?)).await
    }

    // --- [CONNECTIONS]

    async fn between<T>(&self, [from, to]: [&Database; 2], work: impl AsyncFnOnce(&mut Move<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (former, destination, schema) = (from.to_string(), to.to_string(), Schema::default());
        let moving = self.connected(from, async |leaving| {
            self.connected(to, async |arriving| {
                let (source, target) = (Home { connection: leaving, schema: &schema }, Home { connection: arriving, schema: &schema });
                work(&mut Move { source, target, former: &former, destination: &destination, definition: &self.definition }).await
            })
            .await
        });
        Box::pin(moving).await.map_err(|failure| failure.during(format!("move {} from {from} to {to}", self.address)))
    }

    async fn upgrade<'exchange>(&self, exchange: &MessageExchange, databases: impl IntoIterator<Item = &'exchange Database>) -> Result<(), DeploymentError> {
        for database in databases.into_iter().filter(|database| exchange.is_behind(database)) {
            let mover = engine_role(&database.name, EngineRole::Mover);
            self.connected(database, async |connection| Ok(Schema::default().reconcile(connection, Some(&mover)).await.map(drop)?)).await?;
        }
        Ok(())
    }

    async fn connected<T>(&self, database: &Database, work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let asking = async |server: Administration<'_>| server.with_cluster(&database.name, None, async |connection| Ok(work(connection).await)).await?;
        Box::pin(self.operator.administer(self.run, self.claim.into(), &database.instance, asking)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn definition(address: &Address, name: &str, delivery: &Delivery) -> Option<QueueDefinition<QueueStorage>> {
    let (senders, location) = stored(delivery)?;
    Some(QueueDefinition { name: name.to_owned(), address: Some(address.to_string()), senders, location })
}

pub(super) async fn preview(
    operator: &Operator<'_>,
    run: &Run,
    records: RecordSource<'_>,
    Database { instance, name }: &Database,
    definition: &QueueDefinition<QueueStorage>,
) -> Result<Preview, DeploymentError> {
    let schema = Schema::default();
    let asking = async |server: Administration<'_>| session(&server, name, None, async |connection| Home { connection, schema: &schema }.preview(definition).await).await;
    Box::pin(operator.administer(run, records, instance, asking)).await
}

pub(super) async fn follows_standbys(operator: &Operator<'_>, run: &Run, records: RecordSource<'_>, instance: &Name) -> Result<bool, DeploymentError> {
    let schema = Schema::default();
    let asking = async |server: Administration<'_>| session(&server, server.administrator.database, None, async |connection| Home { connection, schema: &schema }.follows_standbys().await).await;
    Box::pin(operator.administer(run, records, instance, asking)).await
}

pub(crate) async fn converge(operator: &Operator<'_>, run: &Run, claim: &Claim, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<bool, DeploymentError> {
    let (address, is_moving) = (&step.change.address, step.receipt().is_some() || matches!(step.change.observed, Some(Observed::Queue(_))));
    let Some((name, store, delivery)) = step.change.work.queue(address).filter(|_| is_moving) else { return Ok(false) };
    let home = located(&claim.state().services, store).ok_or_else(|| refused(store, "has no recorded database"))?;
    let definition = definition(address, name, delivery).ok_or_else(|| refused(address, "is stored with another app"))?;
    let relocation = Relocation { operator, run, claim, address, definition, home };
    let was_giving_up = matches!(step.receipt(), Some(Receipt::Message(MoveStage::GivingUp { .. })));
    if was_giving_up && step.request.withdrawal.is_none() {
        step.submit(MoveStage::Moving).await?;
    }
    step.proceed(MoveStage::Moving, async |step, stage| step.bounded(Box::pin(relocation.advance(stage))).await?, MoveStage::undo).await?;
    Ok(true)
}

pub(crate) async fn discard_former(operator: &Operator<'_>, run: &Run, claim: &Claim, instance: &Name) -> Result<(), DeploymentError> {
    let state = claim.state();
    let Some(held) = state.services.instances.get(instance) else { return Ok(()) };
    let is_unowned = |database: &Database| *database.instance == *instance && !held.ownership.iter().any(|ownership| ownership.shares.contains_key(&database.name));
    if !messaging(&state.services).any(|database| is_unowned(&database)) {
        return Ok(());
    }
    let exchange = MessageExchange::read(operator, run, iter::empty::<&Instance<()>>(), (&state, claim.into()), |_| true).await;
    let left = exchange.left_behind().into_iter().filter(|database| is_unowned(database)).map(|database| database.name.as_str()).collect::<BTreeSet<_>>();
    if left.is_empty() {
        return Ok(());
    }
    let discarding = async |server: Administration<'_>| discard_empty(&server, held, &left).await;
    let discarded = Box::pin(operator.administer(run, claim.into(), instance, discarding)).await?;
    let forgetting = claim.update(|next| {
        next.services.instances.get_mut(instance).into_iter().for_each(|held| discarded.iter().for_each(|name| held.release(name)));
        Ok::<_, DeploymentError>(())
    });
    forgetting.await
}

fn waiting(blocker: &Blocker) -> String {
    match blocker {
        Blocker::Leases(leases) => {
            let handlers = leases.iter().map(|lease| match &lease.process {
                Some(process) => format!("{} in {process}", lease.job),
                None => lease.job.to_string(),
            });
            format!("handlers at its former database still run, and no other starts there: {}", handlers.format(", "))
        }
        Blocker::Standbys(standbys) => format!("standbys have yet to receive it: {}", standbys.iter().format(", ")),
    }
}
