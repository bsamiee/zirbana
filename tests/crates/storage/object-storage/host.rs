use core::error::Error;
use std::io;
use std::sync::Arc;

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_types::{SdkConfig, sdk_config::Builder};
use uuid::Uuid;
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_object_storage::servers::{Engine, Server};

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod buckets;
mod container;
mod retention;
mod servers;
mod transfers;

// --- [FIXTURES] ------------------------------------------------------------------------

const REGION: &str = "us-east-1";

const MULTIPART: usize = 20 * 1024 * 1024;

type Failure = Box<dyn Error + Send + Sync>;

fn intact() -> Arc<Failpoint> { Failpoint::off() }

fn config(endpoint: &str, id: &str, secret: &str, point: &Arc<Failpoint>) -> Builder {
    SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(wire::sdk(aws_smithy_http_client::Builder::new().build_http(), point))
        .region(Region::from_static(REGION))
        .endpoint_url(endpoint)
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(id, secret, None, None, "case")))
        .retry_config(RetryConfig::disabled())
}

fn start(engine: Engine, id: &str, secret: &str) -> io::Result<String> {
    let service = match engine {
        Engine::Seaweedfs => Service::seaweedfs(id, secret),
        Engine::Rustfs => Service::rustfs(id, secret),
    };
    service.map(|service| service.url())
}

async fn bucket_on(engine: Engine) -> Result<(Server, String), Failure> {
    let [id, secret, bucket] = core::array::from_fn(|_| Uuid::new_v4().simple().to_string());
    let endpoint = start(engine, &id, &secret)?;
    let settings = config(&endpoint, &id, &secret, &intact())
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    let server = Server::new(engine, &settings);
    server.storage().s3().create_bucket().bucket(&bucket).send().await?;
    Ok((server, bucket))
}

fn s3(config: &SdkConfig) -> aws_sdk_s3::config::Builder { aws_sdk_s3::config::Builder::from(config).force_path_style(true) }

async fn swept(fault: Fault, width: usize, run: impl AsyncFn(&Arc<Failpoint>) -> Result<(), Failure>) -> Result<(), Failure> {
    sweep(fault, width, run).await.map(drop).map_err(|broken| format!("{}: {:?}", broken.point, broken.source).into())
}

async fn every_fault(width: usize, run: impl AsyncFn(&Arc<Failpoint>) -> Result<(), Failure>) -> Result<(), Failure> {
    for fault in [Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter] {
        swept(fault, width, &run).await?;
    }
    Ok(())
}
