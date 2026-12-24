use core::num::NonZero;
use core::time::Duration;
use std::sync::Arc;

use futures::{StreamExt, stream};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::Serialize;
use serde_with::serde_as;
use tokio::time::Instant;
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::network::Endpoint;
use zirbana::project::Document;
use zirbana_telemetry::Batch;
use zirbana_telemetry::prometheus::{FamilyError, Scrape, ScrapeError, scrape};

use super::Sampling;
use crate::report::outcomes::{ErrorReport, Outcome};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize)]
pub(super) struct EndpointSample {
    pub(super) service: Name,
    pub(super) endpoint: Endpoint,
    #[serde_as(serialize_as = "Outcome")]
    pub(super) outcome: Result<Batch, Arc<ScrapeError>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) refused: Vec<FamilyError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn sample(document: &Document, environment: &Environment, sampling: &Sampling) -> Vec<EndpointSample> {
    const LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
    if environment.prometheus.is_empty() {
        return Vec::new();
    }
    let client = reqwest::Client::builder().build().map_err(|source| Arc::new(ScrapeError::from(source)));
    let scraping = stream::iter(&environment.prometheus).map(async |target| {
        let scraped = async {
            let attributes = Attributes::from([
                KeyValue::new(SERVICE_NAMESPACE, document.backend.to_string()),
                KeyValue::new(DEPLOYMENT_ENVIRONMENT_NAME, environment.id.name().to_string()),
                KeyValue::new(SERVICE_NAME, target.service.to_string()),
            ])
            .0;
            let resource = Resource { attributes, ..Resource::default() };
            let timeout = Duration::from(target.timeout.or(document.timeout).unwrap_or_else(Ready::within));
            let remaining = sampling.until.map_or(timeout, |until| timeout.min(until.saturating_duration_since(Instant::now())));
            let limit = target.maximum.map_or(LIMIT, |size| size.0);
            scrape(client.as_ref().map_err(Arc::clone)?, target.endpoint.as_ref(), remaining, limit, resource).await.map_err(Arc::new)
        };
        let (outcome, refused) = scraped.await.map_or_else(|error| (Err(error), Vec::new()), |Scrape { batch, refused }| (Ok(batch), refused));
        EndpointSample { service: target.service.clone(), endpoint: target.endpoint.clone(), outcome, refused }
    });
    scraping.buffered(sampling.parallel.get()).collect().await
}
