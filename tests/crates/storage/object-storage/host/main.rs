#![feature(default_field_values)]

use core::error::Error;
use std::sync::Arc;

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, SharedCredentialsProvider};
use aws_types::SdkConfig;
use aws_types::sdk_config::Builder;
use zirbana_faults::{Fault, Line, sweep, wire};

mod buckets;
mod tenants;
mod versions;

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

async fn every_fault(width: usize, run: impl AsyncFn(&Arc<Line>) -> Result<(), Failure>) -> Result<(), Failure> {
    for fault in [Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter] {
        sweep(fault, width, &run).await.map_err(|broken| format!("{}: {:?}", broken.line, broken.source))?;
    }
    Ok(())
}
