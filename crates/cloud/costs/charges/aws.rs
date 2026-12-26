use core::{iter, ops::Range};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, ResultByTime};
use futures::{StreamExt, future::join3, stream};
use itertools::Itertools;
use jiff::{Timestamp, ToSpan, civil::Date, tz::TimeZone};
use rust_decimal::Decimal;
use zirbana_accounts::aws::{Account, account_id, read_error};
use zirbana_accounts::{Provider, ProviderError, http::pages};

use super::{Billing, Charge, ChargeCategory, Statement};

// --- [VALUES] --------------------------------------------------------------------------

const COST: &str = "UnblendedCost";
const QUANTITY: &str = "UsageQuantity";

const NON_USAGE_RECORD_TYPES: [(ChargeCategory, &[&str]); 4] = [
    (ChargeCategory::Adjustment, &["Refund"]),
    (ChargeCategory::Credit, &["Credit"]),
    (ChargeCategory::Purchase, &["Fee", "RIFee", "SavingsPlanRecurringFee", "SavingsPlanUpfrontFee"]),
    (ChargeCategory::Tax, &["Tax"]),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError> {
        let account = account_id(self.config()).await?;
        let client = Client::new(self.config());
        let resource_window_start = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).max(period.start).min(period.end);
        let (by_resource, older_by_region, non_usage) = Box::pin(join3(
            charges(&client, &account, &Dimension::ResourceId, resource_window_start..period.end),
            charges(&client, &account, &Dimension::Region, period.start..resource_window_start),
            charges(&client, &account, &Dimension::RecordType, period.clone()),
        ))
        .await;
        let complete_by_resource = by_resource.iter().all(Result::is_ok);
        let recent_start = if complete_by_resource { period.end } else { resource_window_start };
        let recent_by_region = charges(&client, &account, &Dimension::Region, recent_start..period.end).await;
        let covered =
            recent_by_region.iter().any(Result::is_err).then(|| recent_by_region.iter().filter_map(|row| row.as_ref().ok()).map(|row| (row.period_start, &row.service_name)).collect::<BTreeSet<_>>());
        let recent = by_resource.into_iter().filter_ok(|row| complete_by_resource || covered.as_ref().is_some_and(|seen| !seen.contains(&(row.period_start, &row.service_name)))).collect::<Vec<_>>();
        Ok(Statement::new(Provider::Aws, Some(account), period, recent.into_iter().chain(recent_by_region).chain(older_by_region).chain(non_usage)))
    }
}

async fn charges(client: &Client, account: &str, detail: &Dimension, Range { start, end }: Range<Date>) -> Vec<Result<Charge, ProviderError>> {
    let listed = pages(Provider::Aws, None, async |token: Option<String>| {
        let interval = DateInterval::builder().start(start.to_string()).end(end.to_string()).build().map_err(ProviderError::sdk(Provider::Aws, "form the Cost Explorer date range"))?;
        let among = |key: Dimension, values: Vec<String>| Expression::builder().dimensions(DimensionValues::builder().key(key).set_values(Some(values)).build()).build();
        let non_usage = among(Dimension::RecordType, NON_USAGE_RECORD_TYPES.iter().flat_map(|(_, record_types)| *record_types).map(|kind| (*kind).to_owned()).collect());
        let record_types = if *detail == Dimension::RecordType { non_usage } else { Expression::builder().not(non_usage).build() };
        let filter = Expression::builder().and(among(Dimension::LinkedAccount, vec![account.to_owned()])).and(record_types).build();
        let groups = [&Dimension::Service, detail].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
        let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
        macro_rules! read {
            ($call:expr, $operation:literal) => {{
                let request = $call.time_period(interval).granularity(Granularity::Daily).filter(filter).set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token);
                let answer = request.send().await.map_err(read_error($operation))?;
                (answer.results_by_time, answer.next_page_token)
            }};
        }
        let (days, next) = match detail {
            Dimension::ResourceId => read!(client.get_cost_and_usage_with_resources(), "read Cost Explorer usage by resource"),
            Dimension::RecordType => read!(client.get_cost_and_usage(), "read Cost Explorer fees, taxes, credits and refunds"),
            _ => read!(client.get_cost_and_usage(), "read Cost Explorer usage by region"),
        };
        let days = days.ok_or_else(|| ProviderError::sdk(Provider::Aws, "read Cost Explorer charges")("the response omitted ResultsByTime"))?;
        Ok((days.iter().flat_map(|day| day.groups().iter().map(|group| charge(detail, day, group))).collect::<Vec<_>>(), Ok(next.filter(|page| !page.is_empty()).map(Some))))
    });
    stream::iter((start < end).then_some(listed)).flatten().map(Result::flatten).collect().await
}

fn charge(detail: &Dimension, day: &ResultByTime, group: &Group) -> Result<Charge, ProviderError> {
    let unreadable = || ProviderError::sdk(Provider::Aws, "read a Cost Explorer charge")(format!("incomplete row for {:?}", group.keys()));
    let metric = |name| {
        let value = group.metrics()?.get(name)?;
        Some((value.amount()?.parse::<Decimal>().ok()?, value.unit().filter(|unit| !matches!(*unit, "" | "N/A"))?.to_owned()))
    };
    let group_key = |wanted: Dimension| {
        let (_, key) = iter::zip([&Dimension::Service, detail], group.keys()).find(|(dimension, _)| **dimension == wanted)?;
        (!matches!(key.as_str(), "" | "NoRegion" | "NoResourceId")).then(|| key.clone())
    };
    let (billed_cost, billing_currency) = metric(COST).ok_or_else(unreadable)?;
    let (quantity, unit) = metric(QUANTITY).unzip();
    let description = group_key(Dimension::RecordType);
    let category =
        NON_USAGE_RECORD_TYPES.iter().find(|(_, record_types)| description.as_deref().is_some_and(|kind| record_types.contains(&kind))).map_or(ChargeCategory::Usage, |(category, _)| *category);
    Ok(Charge {
        period_start: day.time_period().and_then(|period| period.start().parse().ok()).ok_or_else(unreadable)?,
        category,
        billed_cost,
        billing_currency,
        quantity,
        unit,
        service_name: group_key(Dimension::Service),
        region_id: group_key(Dimension::Region),
        resource_id: group_key(Dimension::ResourceId),
        description,
        estimated: day.estimated(),
        ..
    })
}
