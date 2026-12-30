use core::error::Error;
use core::num::NonZero;
use core::time::Duration;

use zirbana_jobs::postgres::StreamPage;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema, StoredQueue, StreamStorage};
use zirbana_jobs::{InitialPosition, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};
use zirbana_jobs_tests::postgres::{installed, local, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::SharedServer;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn declaring_an_installed_queue_again_changes_it_with_the_transaction_of_the_caller() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "declared", &[local("orders")]).await?;
    let retention = const { PositiveDuration::new(Duration::from_hours(30 * 24)).unwrap() };
    let longer = QueueDefinition { location: QueueLocation::Local(QueueStorage { retention, stream: None }), ..local("orders") };
    for (commits, expected) in [(false, local("orders")), (true, longer.clone())] {
        let mut applying = pool.begin().await?;
        let declared = schema.declare(&mut applying, None, core::slice::from_ref(&longer)).await?;
        assert_eq!(declared.get("orders").map(StoredQueue::definition), Some(longer.clone()), "what the declaration returns");
        if commits {
            applying.commit().await?;
        } else {
            applying.rollback().await?;
        }
        assert_eq!(schema.queue("orders").find(&pool).await?.map(|queue| queue.definition()), Some(expected), "the queue afterwards, where committing is {commits}");
    }
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_schema_of_another_name_keeps_its_own_streams_beside_the_first_one() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let events = stream("events", StreamStorage::default());
    let (pool, billing) = (installed(&server, "named", core::slice::from_ref(&events)).await?, Schema::new("billing").ok_or("a schema name")?);
    billing.install(&mut *pool.acquire().await?).await?;
    billing.define(&pool, &events).await?;
    billing.stream("events").typed().send(&pool, &NewJob::new(&"kept")?).await?;
    let reader = Postgres::new(pool.clone(), billing.clone()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let read = work(&reader).await?;
    assert_eq!(read.envelope().decode::<&str>()?, "kept");
    read.complete(Outcome::Completed).await?;
    let start = Schema::default().stream("events").cursor(&pool, InitialPosition::Start).await?;
    let page = Schema::default().stream("events").records(&pool, &start, NonZero::<u16>::MAX).await?;
    assert!(matches!(&page, StreamPage::Records(records) if records.is_empty()), "{page:?} in the schema beside it");
    Ok(server.drop_database(&pool).await?)
}
