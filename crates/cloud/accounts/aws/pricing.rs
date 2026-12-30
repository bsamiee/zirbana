use core::future::ready;

use aws_sdk_pricing::config::{Builder, Region};
use aws_sdk_pricing::types::{Filter, FilterType};
use aws_types::SdkConfig;
use futures::{Stream, TryFutureExt, TryStreamExt};
use serde::de::DeserializeOwned;

use super::{home_region, items};
use crate::errors::{ProviderError, Refusal};
use crate::http::parse;
use crate::provider::Provider;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn products<'scope, T>(config: &'scope SdkConfig, service_code: &'scope str, terms: impl IntoIterator<Item = (&'scope str, &'scope str)>) -> impl Stream<Item = Result<T, ProviderError>> + 'scope
where T: DeserializeOwned + 'scope {
    let filters = terms.into_iter().map(|(field, value)| Filter::builder().field(field).value(value).r#type(FilterType::TermMatch).build()).collect::<Result<Vec<_>, _>>();
    let listed = async move {
        let filters = filters.map_err(ProviderError::sdk(Provider::Aws, "build a price list query"))?;
        let region = config.region().map_or("", AsRef::as_ref);
        let home = home_region(region);
        (home != "us-gov-west-1").ok_or_else(|| Provider::Aws.refuse(region, Refusal::Unsupported("AWS GovCloud has no price list endpoint")))?;
        let client = aws_sdk_pricing::Client::from_conf(Builder::from(config).region(Region::new(home)).build());
        let rows = items(client.get_products().service_code(service_code).set_filters(Some(filters)).into_paginator().items().send(), "read the price list");
        Ok(rows.and_then(|json| ready(parse(json.as_bytes()).map_err(ProviderError::sdk(Provider::Aws, "decode a price list product")))))
    };
    listed.try_flatten_stream()
}
