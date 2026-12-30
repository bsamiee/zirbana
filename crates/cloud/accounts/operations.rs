use core::{fmt, iter, time::Duration};

use futures::{FutureExt, TryStreamExt, future::join_all, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[must_use]
    pub fn unrecognized(provider: Provider, operation: impl fmt::Display, status: impl fmt::Display) -> Self {
        Self::Awaiting(format!("{provider} gives {operation} the status {status}, which says neither that it is done nor that it runs. Look at it in the console of the supplier"))
    }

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
