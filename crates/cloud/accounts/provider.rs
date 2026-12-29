use core::{error::Error, fmt, iter, num::NonZero, time::Duration};

use futures::{FutureExt, TryStreamExt, future::join_all, stream};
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
    #[display("RustFS")]
    Rustfs,
    #[display("S3-compatible storage")]
    S3Compatible,
    #[display("SeaweedFS")]
    Seaweedfs,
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
pub struct OperationReceipt {
    provider: String,
    receipt: serde_json::Value,
}

impl OperationReceipt {
    pub fn decode<T>(&self, provider: Provider) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        (self.provider == provider.to_string()).ok_or_else(|| provider.refuse(self, "the operation belongs to another provider"))?;
        provider.decode(&self.receipt)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    first: OperationReceipt,
    others: Vec<OperationReceipt>,
}

impl Operation {
    #[must_use]
    pub fn new(provider: Provider, receipt: serde_json::Value) -> Self { Self { first: OperationReceipt { provider: provider.to_string(), receipt }, others: Vec::new() } }

    #[must_use]
    pub fn collect(operations: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut operations = operations.into_iter();
        let mut batch = operations.next()?;
        batch.others.extend(operations.flat_map(|operation| iter::chain([operation.first], operation.others)));
        Some(batch)
    }

    pub(crate) fn receipts(&self) -> impl Iterator<Item = &OperationReceipt> { iter::chain([&self.first], &self.others) }
}

impl fmt::Display for Operation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}", self.receipts().format(", ")) }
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

impl Progress {
    pub(crate) fn combine(self, next: Self) -> Self {
        match (self, next) {
            (Self::Failed { reason }, Self::Failed { reason: other }) => Self::Failed { reason: format!("{reason}, {other}") },
            (failed @ Self::Failed { .. }, _) | (_, failed @ Self::Failed { .. }) => failed,
            (step @ Self::Awaiting(_), _) | (_, step @ Self::Awaiting(_)) => step,
            (Self::Pending { after }, Self::Pending { after: other }) => Self::Pending { after: after.max(other) },
            (pending @ Self::Pending { .. }, _) | (_, pending @ Self::Pending { .. }) => pending,
            (ending @ Self::Ending { .. }, _) | (_, ending @ Self::Ending { .. }) => ending,
            (Self::Expired, _) | (_, Self::Expired) => Self::Expired,
            (Self::Finished, Self::Finished) => Self::Finished,
        }
    }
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
        join_all(mutations).map(move |results| self.complete(results))
    }

    pub async fn then_each(self, mutations: impl IntoIterator<Item = impl Future<Output = Result<Option<Operation>, ProviderError>>>) -> Result<Self, ProviderError> {
        stream::iter(mutations.into_iter().map(Ok)).try_fold(self, |batch, mutation| mutation.map(move |result| batch.complete([result]))).await
    }

    fn complete(self, results: impl IntoIterator<Item = Result<Option<Operation>, ProviderError>>) -> Result<Self, ProviderError> {
        let (batch, failure) = results.into_iter().fold((self, None), |(batch, failure), result| match result {
            Ok(operation) => (Self { is_begun: true, operation: Operation::collect(batch.operation.into_iter().chain(operation)) }, failure),
            Err(error) => (batch, failure.filter(|first: &ProviderError| !first.is_rejected() || error.is_rejected()).or(Some(error))),
        });
        match failure {
            Some(error) if batch.is_begun => Err(error.unconfirmed()),
            Some(error) => Err(error),
            None => Ok(batch),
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
