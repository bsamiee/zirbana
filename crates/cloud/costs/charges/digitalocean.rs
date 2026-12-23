use core::ops::Range;

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{gather, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{Balance, BillingProvider, Charge, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

#[async_trait(?Send)]
impl BillingProvider for BillingAccount {
    fn provider(&self) -> Provider { PROVIDER }

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let insights = pages(PROVIDER, (period.start, 1_u64), async |(start, page)| {
            let end = start.saturating_add(31.days()).min(period.end);
            let last = end.yesterday().map_err(ProviderError::sdk(PROVIDER, "form the billing window"))?;
            let path = ["billing", "my", "insights", &start.to_string(), &last.to_string()].map(str::to_owned);
            let found = self.client.get::<Insights>(path.iter().map(String::as_str), &[("page", &page.to_string()), ("per_page", "200")]).await?;
            let next = if page < found.total_pages { Some((start, page + 1)) } else { (end < period.end).then_some((end, 1)) };
            Ok((found.data_points.into_iter().map(Insight::charge).collect::<Vec<_>>(), next))
        });
        let (account, balance, (charges, warnings)) = futures::join!(self.client.account(), self.client.get::<Balances>(["customers", "my", "balance"], &[]), gather(insights));
        let team = account.map(|account| account.team().map(str::to_owned));
        let unknown = match &team {
            Ok(Some(_)) => None,
            Ok(None) => Some("DigitalOcean did not report the billing team".to_owned()),
            Err(error) => Some(error.to_string()),
        };
        let warnings = warnings.into_iter().chain(unknown).chain(balance.as_ref().err().map(ToString::to_string)).collect();
        let balances = balance.map_or_default(|held| {
            let amounts = [("account", held.account_balance), ("month to date", held.month_to_date_balance), ("usage", held.month_to_date_usage)];
            amounts.into_iter().filter_map(|(name, amount)| Some(Balance { name, amount: amount?, reported: held.generated_at })).collect()
        });
        Ok(Statement { balances, ..Statement::new(PROVIDER, team.ok().flatten(), period, (charges, warnings)) })
    }
}

#[derive(Deserialize)]
struct Balances {
    account_balance: Option<Decimal>,
    generated_at: Option<Timestamp>,
    month_to_date_balance: Option<Decimal>,
    month_to_date_usage: Option<Decimal>,
}

#[derive(Deserialize)]
struct Insights {
    total_pages: u64,
    data_points: Vec<Insight>,
}

#[derive(Deserialize)]
struct Insight {
    start_date: Option<Date>,
    total_amount: Option<Decimal>,
    currency: Option<String>,
    region: Option<String>,
    sku: Option<String>,
    description: Option<String>,
    group_description: Option<String>,
}

impl Insight {
    fn charge(self) -> Result<Charge, String> {
        let period_start = self.start_date.ok_or_else(|| "A billing insight omitted the usage date".to_owned())?;
        Ok(Charge {
            period_start,
            billed_cost: self.total_amount.ok_or_else(|| format!("The {period_start} billing insight omitted the amount"))?,
            billing_currency: self.currency.unwrap_or_else(|| "USD".to_owned()),
            service_name: self.group_description,
            region_id: self.region,
            sku_id: self.sku,
            resource_id: None,
            description: self.description,
            estimated: true,
        })
    }
}
