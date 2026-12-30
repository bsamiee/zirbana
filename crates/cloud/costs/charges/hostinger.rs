use core::{fmt, iter, ops::Range};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use zirbana_accounts::hostinger::{Client, Subscription};
use zirbana_accounts::{Provider, ProviderError};

use super::{Billing, Entry};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Client {
    fn supplier(&self) -> Provider { Provider::Hostinger }

    fn entries(&self, _: Range<Date>, _: Timestamp) -> Vec<BoxStream<'_, Result<Entry, ProviderError>>> {
        let subscriptions = self.subscriptions().map_ok(|listed| stream::iter(listed.into_iter().map(|subscription| Ok(Entry::Subscription(subscription))))).try_flatten_stream();
        vec![subscriptions.boxed(), stream::iter([Ok(Entry::Omission("every charge, as Hostinger reports only what each subscription costs".to_owned()))]).boxed()]
    }
}

pub(super) fn display(subscription: &Subscription) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let Subscription { id, name, status, currency_code, total_price, renewal_price, is_auto_renewed, expires_at, next_billing_at, .. } = subscription;
        let currency = currency_code.as_ref().map_or_default(|code| format!(" {code}"));
        let texts = [Some(id.clone()), name.clone(), status.as_ref().map(ToString::to_string)].map(|text| text.filter(|text| !text.is_empty()));
        let amounts = [("total", total_price), ("renewal", renewal_price)].map(|(name, amount)| amount.map(|amount| format!("{name} {amount}{currency}")));
        let dates = [("next charge", next_billing_at), ("ends", expires_at)].map(|(name, at)| at.map(|at| format!("{name} {at}")));
        let renewal = is_auto_renewed.map(|renews| if renews { "auto-renew" } else { "no auto-renew" }.to_owned());
        write!(out, "{}", texts.into_iter().chain(amounts).chain(dates).chain(iter::once(renewal)).flatten().format(" · "))
    })
}
