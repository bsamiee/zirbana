use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, slice};

use rstest::rstest;
use zirbana_jobs::postgres::StreamPage;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema, StreamStorage};
use zirbana_jobs::{InitialPosition, NewJob, PositiveDuration, Postgres, WorkerConfig};
use zirbana_jobs_tests::postgres::{installed, local, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{Database, SharedServer};

// --- [FIXTURES] ------------------------------------------------------------------------

const MONTH: PositiveDuration = PositiveDuration::new(Duration::from_hours(30 * 24)).unwrap();

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::committed("COMMIT", MONTH)]
#[case::rolled_back("ROLLBACK", PositiveDuration::week())]
#[tokio::test]
async fn declaring_an_installed_queue_again_changes_it_with_the_transaction_of_the_caller(#[case] ending: &'static str, #[case] retention: PositiveDuration) -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let Database { pool, .. } = &installed(&server, "declared", &[local("orders")]).await?;
    let keeping = |retention| QueueDefinition { location: QueueLocation::Local(QueueStorage { retention, stream: None }), ..local("orders") };
    let longer = keeping(MONTH);
    let mut applying = pool.begin().await?;
    let declared = schema.declare(&mut applying, None, slice::from_ref(&longer)).await?;
    assert_eq!(declared.get("orders").map(|queue| &queue.definition), Some(&longer), "what the declaration returns");
    sqlx::raw_sql(ending).execute(&mut *applying).await?;
    assert_eq!(schema.queue("orders").find(pool).await?.map(|queue| queue.definition), Some(keeping(retention)), "the queue after {ending}");
    Ok(())
}

#[tokio::test]
async fn a_schema_of_another_name_keeps_its_own_streams_beside_the_first_one() -> Result<(), Box<dyn Error>> {
    let (server, events) = (SharedServer::of_this_run()?, stream("events", StreamStorage::default()));
    let billing = Schema::new("billing").ok_or("a schema name")?;
    let Database { pool, .. } = &installed(&server, "named", slice::from_ref(&events)).await?;
    billing.install(&mut *pool.acquire().await?).await?;
    billing.define(pool, &events).await?;
    billing.stream("events").typed().send(pool, &NewJob::new(&"kept")?).await?;
    let reader = Postgres::new(pool.clone(), billing).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(work(&reader).await?.envelope().decode::<&str>()?, "kept");
    let (first, start) = (Schema::default(), InitialPosition::Start);
    let page = first.stream("events").records(pool, &first.stream("events").cursor(pool, start).await?, NonZero::<u16>::MAX).await?;
    assert_matches!(page, StreamPage::Records(records) if records.is_empty(), "in the schema beside it");
    Ok(())
}
