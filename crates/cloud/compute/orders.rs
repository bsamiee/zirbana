use core::fmt;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, ProviderError, Refusal, Resource, Scope, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Orders<T: Resource>: Scope {
    async fn orphans(&self, _: &T::Request<'_>) -> Result<Vec<Orphan<T>>, ProviderError> { Ok(Vec::new()) }

    async fn complete(&self, found: &Observation<T>, _: &T::Request<'_>, _: Uuid) -> Result<Submission, ProviderError> { Ok(Submission::new(&found.identity.id, None)) }

    async fn cancel(&self, orphan: &Orphan<T>) -> Result<Option<Operation>, ProviderError> {
        Err(self.provider().refuse(&orphan.subscription, Refusal::Unsupported("the provider sells without a subscription")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Orphan<T> {
    pub subscription: String,
    pub object: Option<Observation<T>>,
    pub plan: String,
    pub total: Option<Decimal>,
    pub currency: Option<String>,
    pub bought_at: Option<Timestamp>,
}

impl<T: Resource> fmt::Display for Orphan<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { subscription, object, plan, total, currency, bought_at } = self;
        match object {
            Some(object) => write!(formatter, "{} {} of subscription {subscription}", T::KIND, object.identity.id),
            None => write!(formatter, "subscription {subscription}, which has no {} yet", T::KIND),
        }?;
        let price = total.map(|total| [Some(total.to_string()), currency.clone()].into_iter().flatten().join(" "));
        let details = [Some(plan.clone()), price, bought_at.map(|at| format!("bought at {at}"))];
        write!(formatter, " ({})", details.iter().flatten().format(", "))
    }
}
