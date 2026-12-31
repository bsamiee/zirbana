use core::num::NonZero;
use std::sync::Arc;

use bytesize::MIB;
use serde::Deserialize;
use serde_json::{Map, Value};
use serde_with::{DefaultOnError, serde_as};
use zirbana_accounts::ProviderError;
use zirbana_accounts::hostinger::{Client, MinorUnits};
use zirbana_costs::prices::{Charge, Price, Term};
use zirbana_costs::rates::{Currency, Period};

use crate::hardware::Hardware;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Plan {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    metadata: Option<Map<String, Value>>,
    pub(crate) prices: Option<Vec<PlanPrice>>,
}

impl Plan {
    pub(crate) fn is_named(&self, name: &str) -> bool { [&self.id, &self.name].into_iter().flatten().any(|own| own == name) }

    pub(crate) fn hardware(&self) -> Hardware { Hardware::sized(self.count("cpus"), self.count("memory")) }

    pub(crate) fn disk_bytes(&self) -> Option<u64> { self.count("disk_space")?.checked_mul(MIB) }

    fn count(&self, field: &str) -> Option<u64> { self.metadata.as_ref()?.get(field).and_then(|value| value.as_u64().or_else(|| value.as_str()?.trim().parse().ok())).filter(|count| *count > 0) }
}

#[serde_as]
#[derive(Debug, Deserialize)]
pub(crate) struct PlanPrice {
    pub(crate) id: Option<String>,
    #[serde_as(as = "DefaultOnError")]
    #[serde(default)]
    currency: Option<Currency>,
    price: Option<MinorUnits>,
    first_period_price: Option<MinorUnits>,
    #[serde_as(as = "DefaultOnError")]
    #[serde(default)]
    period: Option<NonZero<u32>>,
    #[serde_as(as = "DefaultOnError")]
    #[serde(default)]
    period_unit: Option<Period>,
}

impl PlanPrice {
    pub(crate) fn term(&self) -> Option<(Currency, Term)> {
        let currency = self.currency?;
        let [amount, first_amount] = [self.price, self.first_period_price.filter(|first| Some(*first) != self.price)].map(|units| units?.in_currency(&currency.to_string()));
        Some((currency, Term { id: self.id.clone()?, amount: amount?, first_amount, count: self.period?, period: self.period_unit? }))
    }

    pub(crate) fn price(&self, plan: &str) -> Option<Price> { self.term().map(|(currency, term)| Price { product: plan.to_owned(), charge: Charge::Prepaid { currency, terms: vec![term] } }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn plans(client: &Client) -> Result<Arc<[Plan]>, ProviderError> {
    client.cache.get("plans", async || client.get::<Vec<Plan>>(["billing", "v1", "catalog"], &[("category", "VPS")]).await.map(Arc::from)).await
}
