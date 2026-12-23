use core::ops::Range;

use aws_sdk_costexplorer::Client;
use aws_sdk_costexplorer::config::{Builder, Region};
use aws_sdk_costexplorer::types::{DateInterval, Dimension, DimensionValues, Expression, Granularity, GroupDefinition, GroupDefinitionType};
use aws_types::SdkConfig;
use jiff::civil::Date;
use zirbana_accounts::aws::{account_id, read_error};
use zirbana_accounts::http::collect_pages;
use zirbana_accounts::{Provider, ProviderError};

use super::{Charge, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub config: SdkConfig,
}

impl BillingAccount {
    pub async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let provider = Provider::Aws;
        let account = account_id(&self.config).await?;
        let interval = DateInterval::builder().start(period.start.to_string()).end(period.end.to_string()).build().map_err(ProviderError::sdk(provider, "form the Cost Explorer date range"))?;
        let filter = Expression::builder().dimensions(DimensionValues::builder().key(Dimension::LinkedAccount).values(&account).build()).build();
        let group = |dimension: Dimension| GroupDefinition::builder().r#type(GroupDefinitionType::Dimension).key(dimension.as_str()).build();
        let metric = "UnblendedCost";
        let request = Client::from_conf(Builder::from(&self.config).region(Region::new("us-east-1")).build())
            .get_cost_and_usage()
            .time_period(interval)
            .granularity(Granularity::Daily)
            .filter(filter)
            .group_by(group(Dimension::Service))
            .group_by(group(Dimension::Region))
            .metrics(metric);
        let pages = collect_pages(provider, None, async |token| {
            let response = request.clone().set_next_page_token(token).send().await.map_err(read_error("read Cost Explorer daily usage"))?;
            let rows = response.results_by_time().iter().flat_map(|time| {
                time.groups().iter().map(move |dimension| {
                    let missing = || format!("AWS returned an incomplete Cost Explorer charge for {:?}", dimension.keys());
                    let period_start = time.time_period().ok_or_else(missing)?.start().parse::<Date>().map_err(|error| error.to_string())?;
                    let [service, region] = dimension.keys() else { return Err(missing()) };
                    let value = dimension.metrics().and_then(|metrics| metrics.get(metric)).ok_or_else(missing)?;
                    let billed_cost = value.amount().ok_or_else(missing)?.parse().map_err(|error: rust_decimal::Error| error.to_string())?;
                    Ok(Charge {
                        period_start,
                        billed_cost,
                        billing_currency: value.unit().filter(|unit| !unit.is_empty()).ok_or_else(missing)?.to_owned(),
                        service_name: (!service.is_empty()).then(|| service.clone()),
                        region_id: (!region.is_empty()).then(|| region.clone()),
                        sku_id: None,
                        resource_id: None,
                        description: None,
                        estimated: time.estimated(),
                    })
                })
            });
            let next = response
                .next_page_token()
                .map(|cursor| (!cursor.is_empty()).then(|| Some(cursor.to_owned())).ok_or_else(|| "AWS returned an empty Cost Explorer continuation token".to_owned()))
                .transpose();
            Ok((rows.collect(), next))
        })
        .await;
        Ok(Statement::new(provider, Some(account), period, pages))
    }
}
