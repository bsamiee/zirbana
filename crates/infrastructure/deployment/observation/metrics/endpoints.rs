use core::num::NonZero;
use core::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry_proto::{tonic::resource::v1::Resource, transform::common::tonic::Attributes};
use tokio::time::Instant;
use zirbana::app::process::Ready;
use zirbana::telemetry::Scrape;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::prometheus::{Scraper, Target};

use super::{Reading, Sampler, Source, Subject, failures};
use crate::definition::disclosure::Withheld;
use crate::host::each;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampler<'_> {
    pub(super) async fn endpoints(&self, scraper: &Scraper, targets: &[Scrape]) -> Vec<Reading> {
        const LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
        let scraping = each(targets, self.parallel, async |scrape| {
            let identity = ServiceIdentity { name: Some(scrape.service.to_string()), instance: Some(scrape.target().to_owned()), ..self.identity.clone() };
            let subject = Subject::new(identity, [KeyValue::new("collection.target", scrape.identity())]);
            let resource = Resource { attributes: Attributes::from(subject.resource().chain([Source::Prometheus.label()])).0, ..Resource::default() };
            let limit = Duration::from(scrape.timeout.unwrap_or_else(Ready::within));
            let within = self.until.map_or(limit, |until| limit.min(until.saturating_duration_since(Instant::now())));
            match scraper.scrape(scrape.endpoint.as_ref(), within, scrape.maximum.map_or(LIMIT, |size| size.0), Target { resource, .. }).await {
                Ok(exposed) => Reading { failure: failures(&exposed.errors), ..subject.measured(Source::Prometheus, exposed.batch) },
                Err(error) => {
                    let operation = format!("scrape {}", Withheld::from(scrape.endpoint.clone()));
                    subject.failed(Source::Prometheus, DeploymentError::reported(FailureClass::Unavailable, error).during(operation))
                }
            }
        });
        scraping.await
    }
}
