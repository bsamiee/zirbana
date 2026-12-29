use core::num::NonZero;
use core::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry_proto::{tonic::resource::v1::Resource, transform::common::tonic::Attributes};
use tokio::time::Instant;
use zirbana::app::process::Ready;
use zirbana::telemetry::Scrape;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::prometheus::Scraper;

use super::{Reading, Sampling, Subject, failures};
use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::errors::class::FailureClass;
use crate::plan::inventory::each;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampling {
    pub(super) async fn endpoints(&self, scraper: &Scraper, collector: &ServiceIdentity, targets: &[Scrape]) -> Vec<Reading> {
        const LIMIT: NonZero<u64> = NonZero::new(16 * 1024 * 1024).unwrap();
        let scraping = each(targets, self.parallel, async |scrape| {
            let identity = ServiceIdentity { name: Some(scrape.service.to_string()), instance: Some(scrape.target().to_owned()), ..collector.clone() };
            let resource = Resource { attributes: Attributes::from(identity.attributes()).0, ..Resource::default() };
            let subject = Subject::new(identity, [KeyValue::new("collection.target", scrape.identity())]);
            let limit = Duration::from(scrape.timeout.unwrap_or_else(Ready::within));
            let within = self.until.map_or(limit, |until| limit.min(until.saturating_duration_since(Instant::now())));
            match scraper.scrape(scrape.endpoint.as_ref(), within, scrape.maximum.map_or(LIMIT, |size| size.0), resource).await {
                Ok(read) => {
                    let exposed = read.attributed(subject.resource().chain([KeyValue::new("collection.source", "prometheus")]));
                    Reading { failure: failures(&exposed.refused), ..subject.measured("prometheus", exposed.batch) }
                }
                Err(error) => {
                    let operation = format!("scrape {}", Withheld::from(scrape.endpoint.clone()));
                    subject.failed("prometheus", DeploymentError::foreign(FailureClass::Unavailable, error).during(operation))
                }
            }
        });
        scraping.await
    }
}
