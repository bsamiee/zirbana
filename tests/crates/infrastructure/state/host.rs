use core::assert_matches;
use core::error::Error;
use std::sync::Arc;

use http::Request;
use object_store::aws::{AmazonS3Builder, AwsAuthorizer, AwsCredential, S3ConditionalPut};
use object_store::client::{HttpConnector, HttpRequestBody, ReqwestConnector};
use object_store::path::Path;
use object_store::{ClientOptions, ObjectStore};
use proptest::{prelude::ProptestConfig, test_runner::TestRunner};
use rstest::rstest;
use tokio::runtime::{Builder, Runtime};
use uuid::Uuid;
use zirbana_docker_tests::{Service, azurite};
use zirbana_postgres_tests::{Database, SharedServer};
use zirbana_state::{Partition, Postgres, Store};
use zirbana_state_tests::over;

use crate::key;
use crate::model::{End, Rivals};
use crate::stores::{keeps, notifies};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn keeps_sealed_state(runtime: &Runtime, store: impl Store + 'static) -> Result<(), Box<dyn Error>> {
    let environment = Partition { key: Some(key()?), ..over(store) };
    runtime.block_on(keeps(&environment))?;
    TestRunner::new(ProptestConfig { max_shrink_iters: 32, ..ProptestConfig::with_cases(8) }).run(&Rivals::ending(&[End::Release, End::TakeOver]), |rivals| {
        let environment = Partition { root: Path::from(Uuid::new_v4().to_string()), ..environment.clone() };
        Ok(runtime.block_on(rivals.hold(&environment))?)
    })?;
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn s3(bucket: &str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> {
    let ([id, secret], region) = (["trial", "trial-secret"], "us-east-1");
    let endpoint = Service::seaweedfs(id, secret)?.url();
    let mut creation = Request::put(format!("{endpoint}/{bucket}")).body(HttpRequestBody::empty())?;
    AwsAuthorizer::new(&AwsCredential { key_id: id.to_owned(), secret_key: secret.to_owned(), token: None }, "s3", region).try_authorize(&mut creation, None)?;
    let status = ReqwestConnector::default().connect(&ClientOptions::new().with_allow_http(true))?.execute(creation).await?.status();
    status.is_success().ok_or_else(|| format!("SeaweedFS answered {status} to a new bucket"))?;
    let builder = AmazonS3Builder::new().with_endpoint(endpoint).with_allow_http(true).with_region(region).with_bucket_name(bucket);
    Ok(Arc::new(builder.with_access_key_id(id).with_secret_access_key(secret).with_conditional_put(S3ConditionalPut::ETagMatch).build()?))
}

async fn azure(container: &str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> { Ok(azurite(container).await?.1) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure(azure)]
#[case::s3(s3)]
fn an_object_store_keeps_state(#[case] open: impl AsyncFn(&str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let store = runtime.block_on(open("state"))?;
    keeps_sealed_state(&runtime, store)
}

#[test]
fn postgresql_keeps_state() -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let _context = runtime.enter();
    let Database { name, server, .. } = &runtime.block_on(SharedServer::of_this_run()?.database("state"))?;
    let store = runtime.block_on(Postgres::open(server.login(name)))?;
    runtime.block_on(notifies(&over(store.clone())))?;
    keeps_sealed_state(&runtime, store)
}

#[tokio::test]
async fn postgresql_answers_a_request_whose_connection_it_ended() -> Result<(), Box<dyn Error>> {
    const ENDING: &str = "
        CREATE SEQUENCE public.attempts;
        CREATE FUNCTION public.end_first() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF nextval('public.attempts') = 1 THEN PERFORM pg_terminate_backend(pg_backend_pid()); END IF;
            RETURN NEW;
        END $$;
        CREATE TRIGGER end_first BEFORE INSERT ON public.state_records FOR EACH ROW EXECUTE FUNCTION public.end_first();";
    let database = SharedServer::of_this_run()?.database("ended").await?;
    let (store, key) = (Postgres::open(database.server.login(&database.name)).await?, Path::from("record"));
    database.execute(ENDING).await?;
    let version = store.write(&key, None, "contents".into()).await?;
    let stored = store.read(&key).await?.map(|stored| (stored.version, stored.bytes));
    assert_eq!(stored, version.map(|version| (version, "contents".into())));
    assert!(stored.is_some(), "the write was given up with its first connection");
    Ok(())
}

#[tokio::test]
async fn postgresql_refuses_a_value_larger_than_it_keeps() -> Result<(), Box<dyn Error>> {
    let Database { name, server, .. } = &SharedServer::of_this_run()?.database("refused").await?;
    let (store, key) = (Postgres::open(server.login(name)).await?, Path::from("record"));
    assert_matches!(store.write(&key, None, vec![0; 1 << 30].into()).await, Err(object_store::Error::NotSupported { .. }));
    assert_matches!(store.read(&key).await, Ok(None));
    Ok(())
}
