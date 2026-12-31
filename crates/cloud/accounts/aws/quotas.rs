use core::iter;
use std::{borrow::Cow, sync::Arc};

use aws_sdk_servicequotas::Client;
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::{TryStreamExt, future::join};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;

use super::{Account, items};
use crate::errors::ProviderError;
use crate::provider::Provider;
use crate::quotas::{Quota, QuotaScope};
use crate::supplier::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServiceQuotas {
    scope: QuotaScope,
    limits: Arc<[ServiceQuota]>,
    observed: Timestamp,
}

impl ServiceQuotas {
    pub async fn read(account: &Account, service: &str, observed: Timestamp) -> Result<Self, ProviderError> {
        let list = async || {
            let client = Client::new(account.config());
            let applied = items(client.list_service_quotas().service_code(service).into_paginator().items().send()).try_collect::<Vec<_>>();
            let defaults = items(client.list_aws_default_service_quotas().service_code(service).into_paginator().items().send()).try_collect::<Vec<_>>();
            let (applied, defaults) = join(applied, defaults).await;
            Ok::<Arc<[_]>, ProviderError>(applied?.into_iter().chain(defaults?).unique_by(|quota| quota.quota_code.clone()).collect())
        };
        let (owner, limits) = join(account.account_id(), account.cache.get(service, list)).await;
        Ok(Self { scope: QuotaScope { provider: Provider::Aws, account: owner?, region: Some(account.region()?.to_owned()) }, limits: limits?, observed })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> { self.limits.iter().filter_map(ServiceQuota::quota_name) }

    pub fn quota(&self, name: &str, holder: Option<&str>, used: Option<u64>, required: Option<u64>) -> Result<Quota, ProviderError> {
        let (subject, units) = name.strip_suffix("TiB").map_or((Cow::Borrowed(name), 1.0), |subject| (format!("{subject}GiB").into(), 1_024.0));
        let limit = self.limits.iter().find(|limit| limit.quota_name() == Some(name)).and_then(|limit| (limit.value()? * units).to_u64());
        self.scope.quota(&iter::once(&*subject).chain(holder).join(" "), used, limit, required, self.observed)
    }
}
