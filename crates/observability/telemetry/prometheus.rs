use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::sync::OnceLock;

use http_body_util::{BodyExt, Collected, Limited};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::InstrumentationScope;
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::{tonic::resource::v1::Resource, transform::common::tonic::Attributes};
use opentelemetry_semantic_conventions::attribute::{SERVICE_INSTANCE_ID, SERVICE_NAME};
use prometheus_scraper::ParseError;
use prometheus_scraper::borrowed::MetricFamily;
use prost::bytes::Bytes;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Body, Client, StatusCode, Url};
use tokio::task::{JoinError, spawn_blocking};
use tokio::time::Instant;

use self::families::{Origin, attributes, is_target};
use crate::Batch;
use crate::protocol::encoding::excerpt;
use crate::protocol::is_loopback;
use crate::signals::{instrumentation_scope, unix_nanos};

// --- [MODULES] -------------------------------------------------------------------------

mod exposition;
mod families;
mod histograms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Scrape {
    pub batch: Batch,
    pub errors: Vec<FamilyError>,
}

impl Scrape {
    #[must_use]
    pub fn attributed(mut self, target: impl IntoIterator<Item = opentelemetry::KeyValue>) -> Self {
        let target = Attributes::from(target).0;
        let resources = match &mut self.batch {
            Batch::Metrics(exposed) => exposed.resource_metrics.as_mut_slice(),
            Batch::Logs(_) | Batch::Traces(_) => &mut [],
        };
        resources.iter_mut().filter_map(|metrics| metrics.resource.as_mut()).for_each(|resource| {
            resource.attributes.retain_mut(|attribute| {
                let Some(own) = target.iter().find(|own| own.key == attribute.key) else { return true };
                let label = match attribute.key.as_str() {
                    SERVICE_NAME => "prometheus.job",
                    SERVICE_INSTANCE_ID => "prometheus.instance",
                    _ => return false,
                };
                label.clone_into(&mut attribute.key);
                attribute.value != own.value
            });
            resource.attributes.extend_from_slice(&target);
        });
        self
    }
}

#[derive(Debug)]
pub struct Scraper {
    user_agent: &'static str,
    direct: OnceLock<Client>,
    proxied: OnceLock<Client>,
}

struct Answer {
    format: Option<Exposition>,
    body: Bytes,
    received: Timestamp,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ScrapeError {
    #[error("request Prometheus exposition")]
    Http(#[from] reqwest::Error),
    #[error("Prometheus endpoint returned HTTP {status} {message}")]
    Status { status: StatusCode, message: String },
    #[error("Prometheus exposition exceeded {0} bytes")]
    Size(u64),
    #[error("Prometheus endpoint answered with content type {0:?}")]
    ContentType(HeaderValue),
    #[error("decode Prometheus exposition")]
    Interrupted(#[from] JoinError),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FamilyError {
    #[error("decode a Prometheus metric family")]
    Syntax(#[from] ParseError),
    #[error("metric {metric} lost {} series, first {{{}}}", .series.len(), .series.iter().take(1).flatten().format_with(",", |(name, value), out| out(&format_args!("{name}=\"{value}\""))))]
    Series { metric: String, series: Vec<BTreeMap<String, String>>, source: SeriesFault },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum SeriesFault {
    #[error("the counter is negative or NaN")]
    Counter,
    #[error("the count is missing")]
    Count,
    #[error("the buckets or quantiles contradict each other or the count")]
    Distribution,
    #[error("OTLP has no histogram of a gauge")]
    GaugeHistogram,
    #[error("OTLP counts in whole numbers alone")]
    Fraction,
    #[error("OTLP has no histogram buckets of schema {0}")]
    Schema(i32),
    #[error("the time is outside the range of OTLP")]
    Time,
    #[error("a label is repeated")]
    Labels,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENDPOINTS]

impl Scraper {
    #[must_use]
    pub const fn new(user_agent: &'static str) -> Self { Self { user_agent, direct: OnceLock::new(), proxied: OnceLock::new() } }

    pub async fn scrape(&self, endpoint: &Url, timeout: Duration, max_bytes: NonZero<u64>, mut resource: Resource) -> Result<Scrape, ScrapeError> {
        let started = Instant::now();
        let address = endpoint.authority().rsplit('@').next().filter(|_| resource.attributes.iter().all(|attribute| attribute.key != SERVICE_INSTANCE_ID));
        resource.attributes.extend(attributes(address.map(|address| (SERVICE_INSTANCE_ID, address))));
        let scraped = async |accept: String| {
            let Answer { format, body, received } = self.request(endpoint, timeout.saturating_sub(started.elapsed()), max_bytes, accept).await?;
            let resource = resource.clone();
            let read = spawn_blocking(move || format.unwrap_or_else(|| Exposition::guessed(&body)).parse(&body, received, &resource)).await?;
            Ok::<_, ScrapeError>((format, read))
        };
        Ok(match scraped(Exposition::accept(|_| true)).await? {
            (Some(Exposition::Protobuf), read) if read.errors.iter().any(|error| matches!(error, FamilyError::Syntax(_))) =>
                scraped(Exposition::accept(|offer| offer != Exposition::Protobuf)).await.map_or(read, |(_, text)| text),
            (_, read) => read,
        })
    }

    async fn request(&self, endpoint: &Url, timeout: Duration, max_bytes: NonZero<u64>, accept: String) -> Result<Answer, ScrapeError> {
        let received = Timestamp::now();
        let request = self.client(endpoint)?.get(endpoint.clone()).timeout(timeout).header(ACCEPT, accept);
        let request = request.header("x-prometheus-scrape-timeout-seconds", timeout.as_secs_f64().to_string());
        let response = request.send().await.map_err(reqwest::Error::without_url)?;
        let (status, content_type) = (response.status(), response.headers().get(CONTENT_TYPE).cloned());
        let body = Limited::new(Body::from(response), usize::try_from(max_bytes.get()).unwrap_or(usize::MAX)).collect().await.map(Collected::to_bytes);
        if !status.is_success() {
            let is_plain = endpoint.query().is_none() && endpoint.username().is_empty() && endpoint.password().is_none();
            let message = body.ok().filter(|_| is_plain).and_then(|body| excerpt(&String::from_utf8_lossy(&body))).unwrap_or_default();
            return Err(ScrapeError::Status { status, message });
        }
        let format = content_type.map(|content_type| Exposition::announced(&content_type).ok_or(ScrapeError::ContentType(content_type))).transpose()?;
        let body = body.map_err(|error| error.downcast::<reqwest::Error>().map_or(ScrapeError::Size(max_bytes.get()), |error| error.without_url().into()))?;
        Ok(Answer { format, body, received })
    }

    fn client(&self, endpoint: &Url) -> reqwest::Result<&Client> {
        let client = Client::builder().user_agent(self.user_agent);
        let (cell, client) = if is_loopback(endpoint) { (&self.direct, client.no_proxy()) } else { (&self.proxied, client) };
        cell.get_or_try_init(|| client.build())
    }
}

// --- [EXPOSITIONS]

impl Exposition {
    #[must_use]
    pub fn parse(self, exposition: &[u8], received: Timestamp, resource: &Resource) -> Scrape {
        let (families, malformed): (Vec<_>, Vec<_>) = self.families(exposition).into_iter().partition_result();
        let (targets, families): (Vec<_>, Vec<_>) = families.into_iter().partition(is_target);
        let (converted, faults): (Vec<_>, Vec<_>) = families.iter().map(|family| families::metrics(family, self, unix_nanos(received), resource)).unzip();
        let mut metrics = BTreeMap::<Origin<'_>, Vec<Metric>>::new();
        converted.into_iter().flatten().for_each(|(origin, metric)| metrics.entry(origin).or_default().push(metric));
        let resource_metrics = resource_metrics(&targets, metrics, resource);
        let errors = malformed.into_iter().map(FamilyError::Syntax).chain(faults.into_iter().flatten());
        Scrape { batch: Batch::Metrics(ExportMetricsServiceRequest { resource_metrics }), errors: errors.collect() }
    }
}

fn resource_metrics(targets: &[MetricFamily<'_>], metrics: BTreeMap<Origin<'_>, Vec<Metric>>, resource: &Resource) -> Vec<ResourceMetrics> {
    let described = targets.iter().flat_map(|family| &family.metric).map(|sample| Origin::split(sample, resource)).map(|(origin, labels)| (origin.target, labels)).into_group_map();
    let targets = metrics.into_iter().chunk_by(|(origin, _)| origin.target.clone());
    let resources = targets.into_iter().map(|(target, scopes)| {
        let labels = iter::chain(&target, described.get(&target).into_iter().flatten().flatten()).map(|(name, value)| (*name, *value)).collect::<BTreeMap<_, _>>();
        let mut resource = resource.clone();
        resource.attributes.retain(|attribute| !labels.contains_key(attribute.key.as_str()));
        resource.attributes.extend(attributes(labels));
        ResourceMetrics { resource: Some(resource), scope_metrics: scopes.map(|(origin, metrics)| scope_metrics(origin.scope, metrics)).collect(), ..ResourceMetrics::default() }
    });
    resources.collect()
}

fn scope_metrics(mut labels: BTreeMap<&str, &str>, metrics: Vec<Metric>) -> ScopeMetrics {
    if labels.is_empty() {
        return ScopeMetrics { scope: Some(instrumentation_scope()), metrics, ..ScopeMetrics::default() };
    }
    let [name, version, schema_url] = ["name", "version", "schema_url"].map(|label| labels.remove(label).unwrap_or_default().to_owned());
    ScopeMetrics { scope: Some(InstrumentationScope { name, version, attributes: attributes(labels), ..InstrumentationScope::default() }), metrics, schema_url }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::exposition::Exposition;
