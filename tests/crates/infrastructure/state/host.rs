use core::error::Error;
use std::sync::Arc;

use http::Request;
use object_store::aws::{AmazonS3Builder, AwsAuthorizer, AwsCredential, S3ConditionalPut};
use object_store::client::{HttpConnector, HttpRequestBody, ReqwestConnector};
use object_store::{ClientOptions, ObjectStore};
use rstest::rstest;
use zirbana_docker_tests::{Service, azurite};
use zirbana_postgres_tests::SharedServer;
use zirbana_state::{Environment, Postgres, Store};
use zirbana_state_tests::{keeps, over};

use crate::key;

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

async fn keeps_sealed_state(store: impl Store + 'static) -> Result<(), Box<dyn Error>> { Ok(keeps(&Environment { key: Some(key()?), ..over(store) }).await?) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure(azurite)]
#[case::s3(s3)]
#[tokio::test]
async fn an_object_store_keeps_state(#[case] open: impl AsyncFn(&str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>>) -> Result<(), Box<dyn Error>> { keeps_sealed_state(open("state").await?).await }

#[tokio::test]
async fn postgresql_keeps_state() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    server.with_database("state", async |database| keeps_sealed_state(Postgres::open(server.login(database)).await?).await).await
}
