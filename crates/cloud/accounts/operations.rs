use core::{fmt, future::ready, time::Duration};

use futures::{
    FutureExt, StreamExt, TryFutureExt, TryStreamExt,
    future::{BoxFuture, join_all},
    stream,
};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{ProviderError, present};
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("operation {}", _0.iter().format(", "))]
pub struct Operation(pub(crate) Vec<Value>);

impl Operation {
    pub fn new(receipt: impl Into<Value>) -> Self { Self(vec![receipt.into()]) }

    pub const fn is_finished(&self) -> bool { self.0.is_empty() }
}

impl From<()> for Operation {
    fn from((): ()) -> Self { Self::default() }
}

impl FromIterator<Self> for Operation {
    fn from_iter<Operations: IntoIterator<Item = Self>>(operations: Operations) -> Self { Self(operations.into_iter().flat_map(|operation| operation.0).collect()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Progress {
    Finished,
    Expired,
    Ending,
    Pending { after: Option<Duration> },
    Awaiting(String),
    Failed { reason: String },
}

impl Progress {
    pub fn unrecognized(provider: Provider, operation: impl fmt::Display, status: impl fmt::Display) -> Self {
        Self::Awaiting(format!("{provider} gives {operation} the status {status}, which says neither that it is done nor that it runs. Look at it in the console of the supplier"))
    }

    pub(crate) fn combine(self, next: Self) -> Self {
        match (self, next) {
            (Self::Failed { reason }, Self::Failed { reason: other }) => Self::Failed { reason: format!("{reason}, {other}") },
            (progress, next) => progress.max(next),
        }
    }
}

// --- [MUTATIONS]

#[derive(derive_more::Debug)]
#[must_use = "nothing is sent before the `await`"]
pub struct Mutations<'work>(#[debug(skip)] BoxFuture<'work, Result<Option<Operation>, ProviderError>>);

impl Default for Mutations<'_> {
    fn default() -> Self { Self(ready(Ok(None)).boxed()) }
}

impl<'work> Mutations<'work> {
    pub fn new() -> Self { Self::default() }

    pub fn then<Answer>(self, mutations: impl IntoIterator<Item: Future<Output = Result<Answer, ProviderError>> + Send + 'work>) -> Self
    where Answer: Into<Operation> + Send + 'work {
        let mutations = join_all(mutations);
        Self(self.0.and_then(move |accepted| mutations.map(move |answers| accept(accepted, answers))).boxed())
    }

    pub fn then_each<Answer>(self, mutations: impl IntoIterator<Item: Future<Output = Result<Answer, ProviderError>> + Send + 'work>) -> Self
    where Answer: Into<Operation> + Send + 'work {
        let mutations = mutations.into_iter().collect::<Vec<_>>();
        Self(self.0.and_then(move |accepted| stream::iter(mutations).map(Ok).try_fold(accepted, |accepted, mutation| mutation.map(move |answer| accept(accepted, [answer])))).boxed())
    }
}

impl<'work> IntoFuture for Mutations<'work> {
    type Output = Result<Operation, ProviderError>;

    type IntoFuture = BoxFuture<'work, Self::Output>;

    fn into_future(self) -> Self::IntoFuture { self.0.map_ok(Option::unwrap_or_default).boxed() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn gone(answer: Result<impl Into<Operation>, ProviderError>) -> Result<Operation, ProviderError> { present(answer).map(|sent| sent.map_or_default(Into::into)) }

fn accept<Answer: Into<Operation>>(accepted: Option<Operation>, answers: impl IntoIterator<Item = Result<Answer, ProviderError>>) -> Result<Option<Operation>, ProviderError> {
    let (answers, failures): (Vec<_>, Vec<_>) = answers.into_iter().partition_result();
    let accepted = accepted.into_iter().chain(answers.into_iter().map(Into::into)).reduce(|sent, next| [sent, next].into_iter().collect());
    match failures.into_iter().min_by_key(ProviderError::is_rejected) {
        Some(error) if accepted.is_some() => Err(error.unconfirmed()),
        Some(error) => Err(error),
        None => Ok(accepted),
    }
}
