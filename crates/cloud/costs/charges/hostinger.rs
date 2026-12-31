use core::ops::Range;

use async_trait::async_trait;
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use zirbana_accounts::hostinger::{self, Client, PROVIDER};
use zirbana_accounts::{ProviderError, Refusal};

use super::{Billing, Charge, Subscription};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    fn charges(&self, _: Range<Date>, _: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        const UNREPORTED: Refusal = Refusal::Unsupported("Hostinger reports only what each subscription costs");
        stream::iter([Err(PROVIDER.refuse("the charges of a period", UNREPORTED))]).boxed()
    }

    async fn subscriptions(&self) -> Result<Vec<Subscription>, ProviderError> { Ok(Self::subscriptions(self).await?.into_iter().map(Subscription::from).collect()) }
}

impl From<hostinger::Subscription> for Subscription {
    fn from(bought: hostinger::Subscription) -> Self {
        let [total_price, renewal_price] = [bought.total_price, bought.renewal_price].map(|price| bought.amount(price));
        let period = [bought.billing_period.map(|count| count.to_string()), bought.billing_period_unit];
        Self {
            id: bought.id,
            name: bought.name,
            status: bought.status.map(|status| status.to_string()),
            billing_currency: bought.currency_code.and_then(|code| code.parse().ok()),
            total_price,
            renewal_price,
            billing_period: Some(period.into_iter().flatten().join(" ")).filter(|period| !period.is_empty()),
            is_auto_renewed: bought.is_auto_renewed,
            created_at: bought.created_at,
            next_billing_at: bought.next_billing_at,
            expires_at: bought.expires_at,
        }
    }
}
