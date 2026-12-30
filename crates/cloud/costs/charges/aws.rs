use core::ops::Range;
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, ResultByTime};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use jiff::{Timestamp, ToSpan, civil::Date, tz::TimeZone};
use rust_decimal::Decimal;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{Provider, ProviderError, http::pages};

use super::{Billing, Charge, ChargeCategory, Entry};

// --- [VALUES] --------------------------------------------------------------------------

const COST: &str = "UnblendedCost";
const QUANTITY: &str = "UsageQuantity";

const USAGE: [&str; 4] = ["DiscountedUsage", "SavingsPlanCoveredUsage", "SavingsPlanNegation", "Usage"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Breakdown {
    Regions,
    Resources,
    RecordTypes,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    fn supplier(&self) -> Provider { Provider::Aws }

    fn entries(&self, Range { start, end }: Range<Date>, at: Timestamp) -> Vec<BoxStream<'_, Result<Entry, ProviderError>>> {
        let recent = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).max(start).min(end);
        let by_resource = async move {
            match charges(self, Breakdown::Resources, recent..end).try_collect::<Vec<_>>().await {
                Ok(entries) => stream::iter(entries).map(Ok).left_stream(),
                Err(error) => {
                    let resources = format!("resources since {recent}, so the charges name their region alone: {}", Report::new(error));
                    stream::iter([Ok(Entry::Omission(resources))]).chain(charges(self, Breakdown::Regions, recent..end)).right_stream()
                }
            }
        };
        let account = async move { self.account_id().await.map(Entry::Account) };
        vec![account.into_stream().boxed(), charges(self, Breakdown::Regions, start..recent).boxed(), by_resource.flatten_stream().boxed(), charges(self, Breakdown::RecordTypes, start..end).boxed()]
    }
}

fn charges(account: &Account, breakdown: Breakdown, period: Range<Date>) -> impl Stream<Item = Result<Entry, ProviderError>> + Send + '_ {
    let rows = Some(period).filter(|period| !period.is_empty()).map(|period| {
        let read = move |token| page(account, breakdown, period.clone(), token).map_ok(|(rows, next)| (rows, Ok(next.map(Some))));
        pages(Provider::Aws, None, read)
    });
    stream::iter(rows).flatten().map(|row| row.flatten().map(Entry::Charge))
}

async fn page(account: &Account, breakdown: Breakdown, Range { start, end }: Range<Date>, token: Option<String>) -> Result<(Vec<Result<Charge, ProviderError>>, Option<String>), ProviderError> {
    let (client, own) = (Client::new(account.config()), account.account_id().await?);
    let interval = DateInterval::builder().start(start.to_string()).end(end.to_string()).build().map_err(ProviderError::sdk(Provider::Aws, "form the Cost Explorer date range"))?;
    let among = |key: Dimension, values: Vec<String>| Expression::builder().dimensions(DimensionValues::builder().key(key).set_values(Some(values)).build()).build();
    let usage = among(Dimension::RecordType, USAGE.map(str::to_owned).to_vec());
    let (dimension, record_types) = match breakdown {
        Breakdown::Regions => (Dimension::Region, usage),
        Breakdown::Resources => (Dimension::ResourceId, usage),
        Breakdown::RecordTypes => (Dimension::RecordType, Expression::builder().not(usage).build()),
    };
    let filter = Expression::builder().and(among(Dimension::LinkedAccount, vec![own])).and(record_types).build();
    let groups = [Dimension::Service, dimension].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
    let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
    macro_rules! read {
        ($call:expr, $operation:literal) => {{
            let request = $call.time_period(interval).granularity(Granularity::Daily).filter(filter).set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token);
            let answer = request.send().await.map_err(read_error($operation))?;
            (answer.results_by_time, answer.next_page_token)
        }};
    }
    let (days, next) = match breakdown {
        Breakdown::Regions => read!(client.get_cost_and_usage(), "read Cost Explorer usage by region"),
        Breakdown::Resources => read!(client.get_cost_and_usage_with_resources(), "read Cost Explorer usage by resource"),
        Breakdown::RecordTypes => read!(client.get_cost_and_usage(), "read Cost Explorer fees, taxes, credits and refunds"),
    };
    let days = days.ok_or_else(|| ProviderError::sdk(Provider::Aws, "read Cost Explorer charges")("the response omitted ResultsByTime"))?;
    Ok((days.iter().flat_map(|day| day.groups().iter().map(|group| charge(breakdown, day, group))).collect(), next.filter(|page| !page.is_empty())))
}

fn charge(breakdown: Breakdown, day: &ResultByTime, group: &Group) -> Result<Charge, ProviderError> {
    let unreadable = || ProviderError::sdk(Provider::Aws, "read a Cost Explorer charge")(format!("incomplete row for {:?}", group.keys()));
    let metric = |name| {
        let value = group.metrics()?.get(name)?;
        Some((value.amount()?.parse::<Decimal>().ok()?, value.unit().filter(|unit| !matches!(*unit, "" | "N/A"))?.to_owned()))
    };
    let [service, detail] = group.keys().as_array::<2>().ok_or_else(unreadable)?.each_ref().map(|key| Some(key.clone()).filter(|key| !matches!(key.as_str(), "" | "NoRegion" | "NoResourceId")));
    let (billed_cost, currency) = metric(COST).ok_or_else(unreadable)?;
    let (quantity, unit) = metric(QUANTITY).unzip();
    let charge = Charge {
        period_start: day.time_period().and_then(|period| period.start().parse().ok()).ok_or_else(unreadable)?,
        billed_cost,
        billing_currency: currency.parse().map_err(ProviderError::sdk(Provider::Aws, "read the currency of a charge"))?,
        quantity,
        unit,
        service_name: service,
        estimated: day.estimated(),
        ..
    };
    Ok(match breakdown {
        Breakdown::Regions => Charge { region_id: detail, ..charge },
        Breakdown::Resources => Charge { resource_id: detail, ..charge },
        Breakdown::RecordTypes => {
            let category = match detail.as_deref() {
                Some("Credit") => ChargeCategory::Credit,
                Some("Tax") => ChargeCategory::Tax,
                Some("Fee" | "RIFee" | "SavingsPlanRecurringFee" | "SavingsPlanUpfrontFee" | "Support") => ChargeCategory::Purchase,
                Some(_) | None => ChargeCategory::Adjustment,
            };
            Charge { category, description: detail, ..charge }
        }
    })
}
