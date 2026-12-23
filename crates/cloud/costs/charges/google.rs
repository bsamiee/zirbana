use core::ops::Range;

use async_trait::async_trait;
use google_cloud_billing_v1::client::CloudBilling;
use jiff::civil::Date;
use zirbana_accounts::google::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{BillingProvider, ProjectBilling, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
    pub project: String,
}

#[async_trait]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { Provider::Google }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let provider = Provider::Google;
        let billing = self.client.open(async |credentials| CloudBilling::builder().with_credentials(credentials).build().await).await?;
        let found = billing.get_project_billing_info().set_name(format!("projects/{}", self.project)).send().await.map_err(ProviderError::sdk(provider, "read the project's billing account"))?;
        let account = (!found.billing_account_name.is_empty()).then_some(found.billing_account_name);
        let warnings = (found.billing_enabled || account.is_some()).then(|| "Google Cloud charge rows require the project's BigQuery billing export".to_owned()).into_iter().collect();
        let project_billing = Some(ProjectBilling { project_id: found.project_id, billing_enabled: found.billing_enabled });
        Ok(Statement { project_billing, ..Statement::new(provider, account, period, (Vec::new(), warnings)) })
    }
}
