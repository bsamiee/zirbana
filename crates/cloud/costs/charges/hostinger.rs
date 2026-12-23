use core::ops::Range;

use jiff::civil::Date;
use reqwest::Method;
use zirbana_accounts::hostinger::{Client, Subscription};
use zirbana_accounts::{Provider, ProviderError};

use super::{Details, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

impl BillingAccount {
    pub async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let details = Some(Details::Subscriptions(self.client.subscriptions().await?));
        Ok(Statement { details, ..Statement::new(Provider::Hostinger, None, period, (Vec::new(), Vec::new())) })
    }

    pub async fn set_renewal(&self, subscription: &str, enabled: bool) -> Result<Subscription, ProviderError> {
        let (method, action) = if enabled { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let request = self.client.request(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", action])?;
        let (_, updated) = self.client.write::<Subscription>(request).await?;
        (updated.id == subscription && updated.is_auto_renewed == Some(enabled))
            .then_some(updated)
            .ok_or_else(|| ProviderError::sdk(Provider::Hostinger, "change the subscription renewal")(format!("the response did not confirm renewal state for {subscription}")).unconfirmed())
    }
}
