use core::ops::Range;

use async_trait::async_trait;
use jiff::civil::Date;
use reqwest::Method;
use zirbana_accounts::hostinger::{self, Client};
use zirbana_accounts::{Provider, ProviderError, http};

use super::{BillingProvider, Statement, Subscription};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

#[async_trait(?Send)]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { Provider::Hostinger }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let held = self.client.subscriptions().await?.into_iter().map(|held| Subscription {
            id: held.id,
            name: held.name,
            status: held.status,
            renews: held.is_auto_renewed,
            next_charge: held.next_billing_at,
            ends: held.expires_at,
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
