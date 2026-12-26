use core::{error::Error, fmt, num::NonZero, time::Duration};

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder, Retryable};
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::resource::Observation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Company {
    pub name: &'static str,
    #[serde(skip)]
    pub ignores_case: bool = false,
    #[serde(skip)]
    pub moves_addresses: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Provider {
    #[display("AWS")]
    Aws,
    Azure,
    Backblaze,
    Cloudflare,
    #[display("DigitalOcean")]
    Digitalocean,
    Doppler,
    #[display("GitHub")]
    Github,
    #[display("Google Cloud")]
    Google,
    Hostinger,
    Incus,
    #[display("NetBird")]
    Netbird,
    #[display("OpenBao")]
    OpenBao,
    #[display("S3-compatible storage")]
    S3Compatible,
    Tailscale,
    #[display("{}", _0.name)]
    #[serde(untagged, skip_deserializing)]
    Other(&'static Company),
}

impl Provider {
    pub fn refuse(self, resource: impl fmt::Display, refusal: impl Into<Refusal>) -> ProviderError {
        ProviderError::Refused { provider: self, resource: resource.to_string(), refusal: refusal.into() }
    }

    pub(crate) fn unchangeable(self, id: &str) -> ProviderError { self.refuse(id, Refusal::Unsupported("the provider has no change for it")) }

    pub(crate) fn uncreatable(self, owner: Uuid) -> ProviderError { self.refuse(format_args!("the resource of {owner}"), Refusal::Unsupported("the provider makes it with what holds it")) }

    pub(crate) fn unmarkable(self, id: &str) -> ProviderError { self.refuse(id, Refusal::Unsupported("the provider records no owner on it")) }

    pub fn owner<T>(self, found: &Observation<T>) -> Result<Uuid, ProviderError> { found.owning_request().ok_or_else(|| self.refuse(&found.identity.id, "changing it needs its recorded owner")) }

    pub fn decode<'wire, T>(self, value: impl Deserializer<'wire, Error = serde_json::Error>) -> Result<T, ProviderError>
    where T: Deserialize<'wire> {
        serde_path_to_error::deserialize(value).map_err(ProviderError::sdk(self, "decode the resource"))
    }

    pub fn gibibytes<Count>(self, bytes: NonZero<u64>) -> Result<Count, ProviderError>
    where Count: TryFrom<u64, Error: Into<Box<dyn Error + Send + Sync>>> {
        bytes.get().div_ceil(1 << 30).try_into().map_err(ProviderError::sdk(self, "represent the size in GiB"))
    }

    pub fn unique<T>(self, resource: impl fmt::Display, found: impl IntoIterator<Item = T>) -> Result<Option<T>, ProviderError> {
        found.into_iter().at_most_one().map_err(|_| ProviderError::Unusable { provider: self, defect: "more than one resource", resource: resource.to_string() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{provider} operation {receipt}")]
pub struct Operation {
    provider: String,
    receipt: serde_json::Value,
}

impl Operation {
    #[must_use]
    pub fn new(provider: Provider, receipt: serde_json::Value) -> Self { Self { provider: provider.to_string(), receipt } }

    pub fn receipt<T>(&self, provider: Provider) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        (self.provider == provider.to_string()).ok_or_else(|| provider.refuse(self, "the operation belongs to another provider"))?;
        provider.decode(&self.receipt)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Pending { after: Option<Duration> },
    Awaiting(String),
    Ending { at: Option<Timestamp> },
    Failed { reason: String },
    Finished,
    Expired,
}

#[derive(Debug)]
pub struct PollingBackoff(ExponentialBackoff);

impl Default for PollingBackoff {
    fn default() -> Self { Self(retry_backoff().build()) }
}

impl PollingBackoff {
    pub fn after(&mut self, asked: Option<Duration>) -> Duration { asked.or_else(|| self.0.next()).unwrap_or_default() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: Option<String>,
    pub operation: Option<Operation>,
}

impl Submission {
    #[must_use]
    pub fn new(id: impl Into<String>, operation: impl Into<Option<Operation>>) -> Self { Self { id: Some(id.into()), operation: operation.into() } }
}

#[derive(Debug, Default)]
pub struct MutationBatch {
    pub is_begun: bool,
    pub operation: Option<Operation>,
}

impl MutationBatch {
    pub fn then(self, mutations: impl IntoIterator<Item = impl Future<Output = Result<Option<Operation>, ProviderError>>>) -> impl Future<Output = Result<Self, ProviderError>> {
        let results = join_all(mutations);
        async move {
            let (batch, failure) = results.await.into_iter().fold((self, None), |(batch, failure), result| match result {
                Ok(operation) => (Self { is_begun: true, operation: operation.or(batch.operation) }, failure),
                Err(error) => (batch, failure.filter(|first: &ProviderError| !first.is_rejected() || error.is_rejected()).or(Some(error))),
            });
            match failure {
                Some(error) if batch.is_begun => Err(error.unconfirmed()),
                Some(error) => Err(error),
                None => Ok(batch),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Replay {
    Token { valid: Duration },
    Name,
    Mark,
    Never,
}

impl Replay {
    #[must_use]
    pub fn repeats(self, elapsed: Duration) -> bool {
        match self {
            Self::Token { valid } => elapsed < valid,
            Self::Name => true,
            Self::Mark | Self::Never => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn retry_backoff() -> ExponentialBuilder { ExponentialBuilder::new().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times() }

pub async fn uncontended<T, Sent>(is_contended: fn(&ProviderError) -> bool, send: impl FnMut() -> Sent + Send) -> Result<T, ProviderError>
where Sent: Future<Output = Result<T, ProviderError>> + Send {
    send.retry(retry_backoff().with_total_delay(Some(Duration::from_mins(4)))).when(is_contended).await
}
