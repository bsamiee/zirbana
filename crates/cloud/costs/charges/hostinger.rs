use core::ops::Range;

use async_trait::async_trait;
use jiff::civil::Date;
use reqwest::Method;
use rust_decimal::Decimal;
use zirbana_accounts::hostinger::{self, Client};
use zirbana_accounts::{Provider, ProviderError, http};

use super::{BillingProvider, Statement, Subscription, UpgradePrice};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

#[async_trait]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { Provider::Hostinger }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let price = |cents| Decimal::new(cents, 2);
        let held = self.client.subscriptions().await?.into_iter().map(|held| Subscription {
            id: held.id,
            name: held.name,
            status: held.status,
            currency: held.currency_code,
            total_price: held.total_price.map(price),
            renewal_price: held.renewal_price.map(price),
            billing_period: held.billing_period,
            billing_period_unit: held.billing_period_unit,
            created: held.created_at,
            renews: held.is_auto_renewed,
            next_charge: held.next_billing_at,
            ends: held.expires_at,
            upgrade_prices: held.upgrade_prices.unwrap_or_default().into_iter().map(|upgrade| UpgradePrice { item_price_id: upgrade.item_price_id, price: upgrade.price.map(price) }).collect(),
        });
        Ok(Statement { subscriptions: held.collect(), ..Statement::new(Provider::Hostinger, None, period, (Vec::new(), Vec::new())) })
    }
}

impl BillingAccount {
    pub async fn set_renewal(&self, subscription: &str, enabled: bool) -> Result<hostinger::Subscription, ProviderError> {
        let (method, action) = if enabled { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let path = ["billing", "v1", "subscriptions", subscription, "auto-renewal", action];
        let answer = self.client.send(self.client.request(method, path)?).await;
        let updated: hostinger::Subscription = answer.and_then(http::Response::decode).map_err(ProviderError::mutation)?;
        (updated.id == subscription && updated.is_auto_renewed == Some(enabled))
            .then_some(updated)
            .ok_or_else(|| ProviderError::sdk(Provider::Hostinger, "change the subscription renewal")(format!("the response did not confirm renewal state for {subscription}")).unconfirmed())
    }
}
