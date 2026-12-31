use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use sqlx::PgConnection;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_jobs::postgres::homes::Transfer;
use zirbana_jobs::postgres::moves::{End, Move, MoveError, Obstacle};
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueStorage, Schema};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::Instance;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Next, Until};

use super::discard_empty;
use super::exchange::{MessageExchange, definition, hindrance, located, messaging, stored};
use crate::errors::refused;
use crate::operator::{Claimed, Context};
use crate::services::Administration;
use crate::state::work::continuity::Database;
use crate::state::work::databases::MoveStage;
use crate::state::work::observed::Observed;
use crate::state::work::{Infrastructure, Receipt};
use crate::{DeploymentError, FailureClass, during};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

struct Relocation<'run> {
    claimed: Claimed<'run, Context<'run>>,
    address: &'run Address,
    definition: QueueDefinition<QueueStorage>,
    home: Database,
}

impl Relocation<'_> {
    // --- [STAGES]

    async fn advance(&self, stage: MoveStage) -> Result<Next<MoveStage, ()>, DeploymentError> {
        let exchange = MessageExchange::read(&self.claimed, iter::empty::<&Instance<()>>(), self.claimed.claim.into(), |_| true).await;
        let databases = exchange.databases(None);
        let transfer = databases.transfer(&self.definition.name, self.definition.location.stream.is_some(), &self.home);
        let reason = hindrance(self.address, &transfer);
        let (from, to, senders) = match (transfer, stage) {
            (Transfer::Settled, _) | (Transfer::New, MoveStage::Moving) => {
                let defining = self.claimed.with_queues(self.claimed.claim.into(), &self.home, async |connection, schema| schema.define(connection, &self.definition).await);
                return defining.await.map(Next::Complete);
            }
            (Transfer::Move { from, to, .. }, MoveStage::GivingUp { reason }) if *to == self.home => {
                self.upgrade(&exchange, [from, to]).await?;
                return Ok(self.give_up([from, to]).await?.map_or(Next::Stage(MoveStage::Moving), |_| Next::Undone { reason }));
            }
            (Transfer::New | Transfer::Move { .. } | Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. }, MoveStage::GivingUp { reason }) =>
                return Ok(Next::Undone { reason }),
            (Transfer::Move { from, to, senders, .. }, MoveStage::Moving) if *to == self.home => (from, to, senders),
            (Transfer::Move { from, to, senders, .. }, MoveStage::Moving) => {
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
            Some(reason) => Next::Wait { stage: MoveStage::Moving, until: Until::After(Duration::ZERO), reason },
        })
    }

    async fn relocate(&self, ends: [&Database; 2], senders: &[&Database]) -> Result<Option<String>, DeploymentError> {
        let relocated = self.between(ends, async |moving| {
            let mut arrival = moving.run(TURN).await?;
            for sender in senders {
                let redirected = self.connected(sender, async |connection| Ok(arrival.redirect(&Schema::default(), connection).await?)).await;
                if let Err(failure) = redirected {
                    tracing::warn!(queue = %self.address, %sender, error = %failure, "a sender did not follow its queue yet, and does so by its relay");
                }
            }
            Ok(arrival.open().await.map(drop)?)
        });
        match relocated.await {
            Ok(()) => Ok(None),
            Err(failure) => match failure.find() {
                Some(MoveError::Blocked { blocker, .. }) => Ok(Some(blocker.to_string())),
                _ => Err(failure),
            },
        }
    }

    async fn give_up(&self, ends: [&Database; 2]) -> Result<Option<bool>, DeploymentError> {
        match self.between(ends, async |moving| Ok(moving.give_up().await?)).await {
            Ok(is_undone) => Ok(Some(is_undone)),
            Err(failure) if matches!(failure.find(), Some(MoveError::Refused { obstacle: Obstacle::Arrived, .. })) => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    // --- [CONNECTIONS]

    async fn between<T>(&self, [from, to]: [&Database; 2], work: impl AsyncFnOnce(&mut Move<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (former, destination, schema) = (from.to_string(), to.to_string(), Schema::default());
        let moving = self.connected(from, async |leaving| {
            self.connected(to, async |arriving| {
                let (source, target) = (End { name: &former, connection: leaving, schema: &schema }, End { name: &destination, connection: arriving, schema: &schema });
                work(&mut Move { source, target, definition: &self.definition }).await
            })
            .await
        });
        Box::pin(moving).await.map_err(during(format_args!("move {} from {from} to {to}", self.address)))
    }

    async fn upgrade<'exchange>(&self, exchange: &MessageExchange, databases: impl IntoIterator<Item = &'exchange Database>) -> Result<(), DeploymentError> {
        for database in databases.into_iter().filter(|database| exchange.is_behind(database)) {
            let mover = engine_role(&database.name, EngineRole::Mover);
            self.claimed.with_queues(self.claimed.claim.into(), database, async |connection, schema| schema.reconcile(connection, Some(&mover)).await).await?;
        }
        Ok(())
    }

    async fn connected<T>(&self, database: &Database, work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let asking = async |server: Administration<'_>| server.with_cluster(&database.name, async |connection| Ok(work(connection).await)).await?;
        Box::pin(self.claimed.administer(self.claimed.claim.into(), &database.instance, asking)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn move_queue(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<bool, DeploymentError> {
        let (address, is_moving) = (&step.change.address, step.request.receipt.is_some() || matches!(step.change.observed, Some(Observed::Queue(_))));
        let Some((name, store, delivery)) = step.change.work.queue(address).filter(|_| is_moving) else { return Ok(false) };
        let home = located(&self.state().services, store).ok_or_else(|| refused(store, "has no recorded database"))?;
        let definition = stored(&definition(&home.name, address, name, delivery)).ok_or_else(|| refused(address, "is stored with another app"))?;
        let relocation = Relocation { claimed: *self, address, definition, home };
        let was_giving_up = matches!(step.request.receipt, Some(Receipt::Message(MoveStage::GivingUp { .. })));
        if was_giving_up && step.request.withdrawal().is_none() {
            step.submit(MoveStage::Moving).await?;
        }
        step.proceed(MoveStage::Moving, async |step, stage| step.bounded(Box::pin(relocation.advance(stage))).await?, MoveStage::undo).await?;
        Ok(true)
    }

    pub(crate) async fn discard_moved_databases(&self, instance: &Name) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(held) = state.services.instances.get(instance) else { return Ok(()) };
        let is_unowned = |database: &Database| *database.instance == *instance && !held.ownership.iter().any(|ownership| ownership.shares.contains_key(&database.name));
        if !messaging(&state.services).any(|database| is_unowned(&database)) {
            return Ok(());
        }
        let exchange = MessageExchange::read(self, iter::empty::<&Instance<()>>(), self.claim.into(), |_| true).await;
        let left = exchange.databases(None).drained().into_iter().filter(|database| is_unowned(database)).map(|database| database.name.as_str()).collect::<BTreeSet<_>>();
        if left.is_empty() {
            return Ok(());
        }
        let discarding = async |server: Administration<'_>| discard_empty(&server, held, &left).await;
        let discarded = Box::pin(self.administer(self.claim.into(), instance, discarding)).await?;
        Ok(self.claim.update(|next| next.services.instances.get_mut(instance).into_iter().for_each(|held| discarded.iter().for_each(|name| held.release(name)))).await?)
    }
}
