use core::fmt::Debug;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use zirbana_accounts::{Cache, ProviderError};

use super::{Estimate, Product};
use crate::Gap;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait PriceList: Debug + Send + Sync {
    fn cache(&self) -> &Cache;

    async fn read(&self, query: Query<'_>, day: Date) -> Result<Vec<Product>, ProviderError>;

    async fn products(&self, query: Query<'_>, at: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
        let day = day(at);
        self.cache().get(&format!("{query:?} on {day}"), async || self.read(query, day).await.map(Arc::from)).await
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Query<'query> {
    pub service: &'query str,
    pub region: Option<&'query str> = None,
    pub terms: &'query [(&'query str, &'query str)] = &[],
}

impl Query<'_> {
    pub fn selects(&self, product: &Product) -> bool { self.region.is_none_or(|region| product.is_sold_in(region)) && self.terms.iter().all(|(attribute, value)| product.has(attribute, value)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Estimate {
    pub fn new(subject: &str, list: &Result<Arc<[Product]>, ProviderError>, sells: impl Fn(&Product) -> bool) -> Self {
        list.as_ref().map_or_else(Self::unknown, |products| Self::of(subject, products.iter().filter(|product| sells(product))))
    }

    pub fn unknown(reason: &ProviderError) -> Self { Gap::from(reason).into() }
}

pub(super) fn day(at: Timestamp) -> Date { TimeZone::UTC.to_datetime(at).date() }
