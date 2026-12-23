use core::ops::Range;

use async_trait::async_trait;
use google_cloud_billing_v1::client::CloudBilling;
use jiff::civil::Date;
use zirbana_accounts::google::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{BillingProvider, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
    pub project: String,
}

#[async_trait(?Send)]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { Provider::Google }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let provider = Provider::Google;
        let billing = self.client.open(async |credentials| CloudBilling::builder().with_credentials(credentials).build().await).await?;
        let found = billing.get_project_billing_info().set_name(format!("projects/{}", self.project)).send().await.map_err(ProviderError::sdk(provider, "read the project's billing account"))?;
        let account = (!found.billing_account_name.is_empty()).then_some(found.billing_account_name);
        let warning = if found.billing_enabled { "Google Cloud charge rows require the project's configured BigQuery billing export" } else { "Cloud Billing is disabled for the project" };
        Ok(Statement::new(provider, account, period, (Vec::new(), vec![warning.to_owned()])))
    }
}
