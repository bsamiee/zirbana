use core::ops::Range;

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Billing, Statement};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        Ok(Statement { subscriptions: self.subscriptions().await?, ..Statement::new(Provider::Hostinger, None, period, []) })
    }
}
