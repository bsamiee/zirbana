use core::ops::Range;
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, Group, GroupDefinition, GroupDefinitionType, ResultByTime};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, future::join3, stream, stream::BoxStream};
use jiff::{Timestamp, ToSpan, civil::Date, tz::TimeZone};
use rust_decimal::Decimal;
use zirbana_accounts::aws::{Account, PROVIDER, read_error};
use zirbana_accounts::{ProviderError, Refusal, http::pages};

use super::{Billing, Charge, ChargeCategory};

// --- [VALUES] --------------------------------------------------------------------------

const COST: &str = "UnblendedCost";
const QUANTITY: &str = "UsageQuantity";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Billing for Account {
    fn charges(&self, Range { start, end }: Range<Date>, at: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>> {
        const UNNAMED: Refusal = Refusal::Unsupported("the charges name their region in its place, and no amount is missing");
        let recent = TimeZone::UTC.to_datetime(at).date().saturating_sub(13.days()).max(start).min(end);
        let by_resource = async move {
            match rows(self, Dimension::ResourceId, recent..end).try_collect::<Vec<_>>().await {
                Ok(charges) => charges.into_iter().map(Ok).collect::<Vec<_>>(),
                Err(error) => {
                    let unnamed = PROVIDER.refuse(format_args!("the resource of each charge since {recent} ({})", Report::new(error)), UNNAMED);
                    rows(self, Dimension::Region, recent..end).chain(stream::iter([Err(unnamed)])).collect().await
                }
            }
        };
        let [earlier, others] = [(Dimension::Region, start..recent), (Dimension::RecordType, start..end)].map(|(dimension, period)| rows(self, dimension, period).collect::<Vec<_>>());
        let read = join3(earlier, by_resource, others).map(<[_; 3]>::from).map(|charges| stream::iter(charges.into_iter().flatten()));
        read.flatten_stream().boxed()
    }

    async fn billing_account_id(&self) -> Result<Option<String>, ProviderError> { self.account_id().await.map(Some) }
}

fn rows(account: &Account, dimension: Dimension, period: Range<Date>) -> impl Stream<Item = Result<Charge, ProviderError>> + Send + '_ {
    let rows = Some(period).filter(|period| !period.is_empty()).map(|period| {
        let read = move |token| page(account, dimension.clone(), period.clone(), token).map_ok(|(rows, next)| (rows, Ok(next.map(Some))));
        pages(PROVIDER, None, read)
    });
    stream::iter(rows).flatten().map(Result::flatten)
}

async fn page(account: &Account, dimension: Dimension, Range { start, end }: Range<Date>, token: Option<String>) -> Result<(Vec<Result<Charge, ProviderError>>, Option<String>), ProviderError> {
    const USAGE: [&str; 4] = ["DiscountedUsage", "SavingsPlanCoveredUsage", "SavingsPlanNegation", "Usage"];
    let (client, own) = (Client::new(account.config()), account.account_id().await?);
    let interval = DateInterval::builder().start(start.to_string()).end(end.to_string()).build().map_err(ProviderError::sdk(PROVIDER, "form the Cost Explorer date range"))?;
    let among = |key: Dimension, values: Vec<String>| Expression::builder().dimensions(DimensionValues::builder().key(key).set_values(Some(values)).build()).build();
    let usage = among(Dimension::RecordType, USAGE.map(str::to_owned).to_vec());
    let record_types = if dimension == Dimension::RecordType { Expression::builder().not(usage).build() } else { usage };
    let filter = Expression::builder().and(among(Dimension::LinkedAccount, vec![own])).and(record_types).build();
    let groups = [&Dimension::Service, &dimension].map(|dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build()).to_vec();
    let metrics = [COST, QUANTITY].map(str::to_owned).to_vec();
    macro_rules! read {
        ($call:expr) => {{
            let request = $call.time_period(interval).granularity(Granularity::Daily).filter(filter).set_group_by(Some(groups)).set_metrics(Some(metrics)).set_next_page_token(token);
            let answer = request.send().await.map_err(read_error)?;
            (answer.results_by_time, answer.next_page_token)
        }};
    }
    let (days, next) = if dimension == Dimension::ResourceId { read!(client.get_cost_and_usage_with_resources()) } else { read!(client.get_cost_and_usage()) };
    let days = days.ok_or_else(|| ProviderError::sdk(PROVIDER, "read Cost Explorer charges")("the response omitted ResultsByTime"))?;
    Ok((days.iter().flat_map(|day| day.groups().iter().map(|group| charge(&dimension, day, group))).collect(), next.filter(|page| !page.is_empty())))
}

fn charge(dimension: &Dimension, day: &ResultByTime, group: &Group) -> Result<Charge, ProviderError> {
    let unreadable = || ProviderError::sdk(PROVIDER, "read a Cost Explorer charge")(format!("incomplete row for {:?}", group.keys()));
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
        billing_currency: currency.parse().map_err(ProviderError::sdk(PROVIDER, "read the currency of a charge"))?,
        quantity,
        unit,
        service_name: service,
        estimated: day.estimated(),
        ..
    };
    Ok(match dimension {
        Dimension::Region => Charge { region_id: detail, ..charge },
        Dimension::ResourceId => Charge { resource_id: detail, ..charge },
        _ => {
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
