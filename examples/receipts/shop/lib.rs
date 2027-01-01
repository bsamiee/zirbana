use core::num::NonZero;

use sqlx::{PgPool, types::Uuid};
use zirbana_jobs::resources::{Receiver, Sender};
use zirbana_jobs::{Delivery, JobsError, NewJob, WorkerConfig};
use zirbana_resources::{Channel, Queue, RelationalDatabase};

use crate::resources::messages::ReceiptsMessage;

// --- [MODULES] -------------------------------------------------------------------------

pub mod resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Orders {
    pool: PgPool,
    receipts: Channel<Queue, ReceiptsMessage>,
}

impl Orders {
    pub async fn connect(db: &RelationalDatabase, receipts: Channel<Queue, ReceiptsMessage>) -> sqlx::Result<Self> { Ok(Self { pool: PgPool::connect(&db.pool_url).await?, receipts }) }

    pub async fn place(&self, id: &str, cents: i64) -> Result<Uuid, JobsError> {
        let message = ReceiptsMessage { order: id.to_owned(), cents };
        let mut transaction = self.pool.begin().await?;
        sqlx::query("INSERT INTO orders (id, cents) VALUES ($1, $2)").bind(id).bind(cents).execute(&mut *transaction).await?;
        let job = self.receipts.send(&mut *transaction, &NewJob::new(&message)?.with_key(id.to_owned())).await?;
        transaction.commit().await?;
        Ok(job)
    }

    pub async fn receipt(&self, id: &str) -> sqlx::Result<Option<Uuid>> {
        sqlx::query_scalar::<_, Option<Uuid>>("SELECT receipt FROM orders WHERE id = $1").bind(id).fetch_optional(&self.pool).await.map(Option::flatten)
    }

    pub async fn work(&self, stop: impl Future<Output = ()>) -> Result<(), JobsError> {
        let worker = self.receipts.worker(WorkerConfig::default()).await?;
        worker.run(const { NonZero::new(10).unwrap() }, stop, async |delivery| self.receive(delivery).await).await
    }

    async fn receive(&self, delivery: Delivery<'_>) -> Result<(), JobsError> {
        let ReceiptsMessage { order, .. } = delivery.message(&self.receipts)?;
        let receipt = delivery.envelope().lease.id;
        let completed = delivery.complete_in_transaction(async |connection| {
            sqlx::query("UPDATE orders SET receipt = $2 WHERE id = $1").bind(order).bind(receipt).execute(connection).await?;
            Ok(())
        });
        completed.await
    }
}
