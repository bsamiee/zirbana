use std::collections::BTreeMap;
use std::sync::Arc;

use aws_sdk_servicequotas::Client;
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::{TryStreamExt, future::join};
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;

use super::{Account, PROVIDER, items};
use crate::errors::ProviderError;
use crate::quotas::{QuotaScope, ServiceLimit, ServiceLimits};
use crate::supplier::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn service_limits(&self, service: &str, observed: Timestamp) -> Result<ServiceLimits, ProviderError> {
        let list = async || {
            let client = Client::new(self.config());
            let defaults = items(client.list_aws_default_service_quotas().service_code(service).into_paginator().items().send()).try_collect::<Vec<_>>();
            let applied = items(client.list_service_quotas().service_code(service).into_paginator().items().send()).try_collect::<Vec<_>>();
            let (defaults, applied) = join(defaults, applied).await;
            Ok::<_, ProviderError>(Arc::new(defaults?.into_iter().chain(applied?).filter_map(limit).collect::<BTreeMap<_, _>>()))
        };
        let (owner, limits) = join(self.account_id(), self.cache.get(service, list)).await;
        let scope = QuotaScope { provider: PROVIDER, account: owner?, region: Some(self.region()?.to_owned()) };
        Ok(ServiceLimits { scope, limits: limits?, observed })
    }
}

fn limit(quota: ServiceQuota) -> Option<(String, ServiceLimit)> {
    let listed = quota.quota_name?;
    let (name, units) = match listed.strip_suffix("TiB") {
        Some(subject) => (format!("{subject}GiB"), 1_024.0),
        None => (listed, 1.0),
    };
    Some((name, ServiceLimit { value: quota.value.and_then(|value| (value * units).to_u64()), .. }))
}
