use core::ops::Range;

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryFutureExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use zirbana_accounts::ProviderError;
use zirbana_accounts::hostinger::{self, Client};

use super::{Billing, Statement, Subscription};
use crate::Gap;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    fn parts(&self, _: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Statement, ProviderError>>> {
        let subscriptions = self.subscriptions().map_ok(|listed| Statement { subscriptions: listed.into_iter().map(Subscription::from).collect(), .. });
        let unreported = Gap::Omitted("every charge, as Hostinger reports only what each subscription costs".to_owned());
        vec![subscriptions.into_stream().boxed(), stream::iter([Ok(Statement { gaps: [unreported].into(), .. })]).boxed()]
    }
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
