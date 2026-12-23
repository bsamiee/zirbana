use aws_sdk_pricing::config::{Builder, Region};
use aws_sdk_pricing::types::{Filter, FilterType};
use aws_types::SdkConfig;
use serde::de::DeserializeOwned;

use super::{home_region, read_error};
use crate::errors::ProviderError;
use crate::http::parse;
use crate::provider::Provider;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn products<'filter, T>(config: &SdkConfig, service_code: &str, terms: impl IntoIterator<Item = (&'filter str, &'filter str)>) -> Result<Vec<T>, ProviderError>
where T: DeserializeOwned {
    let filters = terms
        .into_iter()
        .map(|(field, value)| Filter::builder().field(field).value(value).r#type(FilterType::TermMatch).build())
        .collect::<Result<Vec<_>, _>>()
        .map_err(ProviderError::sdk(Provider::Aws, "build a price list query"))?;
    aws_sdk_pricing::Client::from_conf(Builder::from(config).region(endpoint_region(config)?).build())
        .get_products()
        .service_code(service_code)
        .set_filters(Some(filters))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(read_error("read the price list"))?
        .iter()
        .map(|json| parse(json.as_bytes()).map_err(ProviderError::sdk(Provider::Aws, "decode a price list product")))
        .collect()
}

fn endpoint_region(config: &SdkConfig) -> Result<Region, ProviderError> {
    let region = config.region().map_or("", AsRef::as_ref);
    match home_region(region) {
        "us-gov-west-1" => Err(ProviderError::configuration(Provider::Aws, region, "AWS GovCloud has no price list endpoint")),
        home => Ok(Region::from_static(home)),
    }
}
