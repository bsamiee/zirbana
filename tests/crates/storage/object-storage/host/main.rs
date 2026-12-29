#![feature(default_field_values)]

use core::error::Error;
use std::sync::Arc;

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, SharedCredentialsProvider};
use aws_types::{SdkConfig, sdk_config::Builder};
use zirbana_faults::{Fault, Line, sweep, wire};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "transfers")]
mod archives;
mod buckets;
mod retention;
mod tenants;

// --- [FIXTURES] ------------------------------------------------------------------------

const REGION: &str = "us-east-1";

type Failure = Box<dyn Error + Send + Sync>;

fn intact() -> Arc<Line> { Arc::new(Line::intact()) }

fn config(endpoint: &str, id: &str, secret: &str, line: &Arc<Line>) -> Builder {
    SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(wire::sdk(aws_smithy_http_client::Builder::new().build_http(), line))
        .region(Region::from_static(REGION))
        .endpoint_url(endpoint)
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(id, secret, None, None, "case")))
        .retry_config(RetryConfig::disabled())
}

fn s3(config: &SdkConfig) -> aws_sdk_s3::config::Builder { aws_sdk_s3::config::Builder::from(config).force_path_style(true) }

async fn swept(fault: Fault, width: usize, run: impl AsyncFn(&Arc<Line>) -> Result<(), Failure>) -> Result<(), Failure> {
    sweep(fault, width, run).await.map(drop).map_err(|broken| format!("{}: {:?}", broken.line, broken.source).into())
}

async fn every_fault(width: usize, run: impl AsyncFn(&Arc<Line>) -> Result<(), Failure>) -> Result<(), Failure> {
    for fault in [Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter] {
        swept(fault, width, &run).await?;
    }
    Ok(())
}
