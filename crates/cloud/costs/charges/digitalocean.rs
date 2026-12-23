use core::future::ready;
use core::iter::successors;
use core::num::NonZero;
use core::ops::Range;

use futures::{StreamExt, stream};
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::collect_pages;
use zirbana_accounts::{Provider, ProviderError};

use super::{Charge, Details, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

impl BillingAccount {
    pub async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let (account, balance, (charges, mut warnings)) = tokio::join!(self.client.account(), self.client.get::<Balance>(["customers", "my", "balance"], &[]), self.charges(period.clone()));
        let team = account.map(|account| account.team().map(str::to_owned));
        warnings.extend(match &team {
            Ok(Some(_)) => None,
            Ok(None) => Some("DigitalOcean did not report the billing team".to_owned()),
            Err(error) => Some(error.to_string()),
        });
        warnings.extend(balance.as_ref().err().map(ToString::to_string));
        let details = balance.ok().map(Details::Balance);
        Ok(Statement { details, ..Statement::new(Provider::Digitalocean, team.ok().flatten(), period, (charges, warnings)) })
    }

    async fn charges(&self, period: Range<Date>) -> (Vec<Charge>, Vec<String>) {
        let windows =
            successors(Some(period.start), |date| date.checked_add(31.days()).ok()).take_while(|start| *start < period.end).map(|start| start..start.saturating_add(31.days()).min(period.end));
        stream::iter(windows)
            .then(|window| self.insights(window))
            .fold((Vec::new(), Vec::new()), |(mut charges, mut warnings), (rows, gaps)| {
                charges.extend(rows);
                warnings.extend(gaps);
                ready((charges, warnings))
            })
            .await
    }

    async fn insights(&self, period: Range<Date>) -> (Vec<Charge>, Vec<String>) {
        let provider = Provider::Digitalocean;
        let start = period.start.to_string();
        let end = period.end.yesterday().unwrap_or(period.start).to_string();
        collect_pages(provider, 1_u64, async |page| {
            let cursor = page.to_string();
            let response = self.client.get::<Insights>(["billing", "my", "insights", &start, &end], &[("page", &cursor), ("per_page", "200")]).await?;
            let invalid = ProviderError::sdk(provider, "read the next billing insights page");
            match response.current_page.get() {
                actual if actual != page => Err(invalid(format!("page {actual} returned for page {page} over {start}–{end}"))),
                actual if actual > response.total_pages && !(page == 1 && response.total_pages == 0 && response.data_points.is_empty()) =>
                    Err(invalid(format!("page {actual} exceeds {} reported pages over {start}–{end}", response.total_pages))),
                _ => {
                    let charges = response.data_points.into_iter().map(Insight::charge).filter(|row| row.as_ref().map_or(true, |charge| period.contains(&charge.period_start)));
                    Ok((charges.collect(), Ok(page.checked_add(1).filter(|following| *following <= response.total_pages))))
                }
            }
        })
        .await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Balance {
    #[serde(rename = "account_balance")]
    pub account: Option<Decimal>,
    pub generated_at: Option<Timestamp>,
    #[serde(rename = "month_to_date_balance")]
    pub month_to_date: Option<Decimal>,
    pub month_to_date_usage: Option<Decimal>,
}

#[derive(Deserialize)]
struct Insights {
    current_page: NonZero<u64>,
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
