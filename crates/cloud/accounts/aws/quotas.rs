use std::sync::Arc;

use aws_sdk_servicequotas::Client;
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::{TryStreamExt, future::join};
use itertools::Itertools;

use super::{Account, items};
use crate::errors::ProviderError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn service_quotas(&self, service: &str) -> Result<Arc<[ServiceQuota]>, ProviderError> {
        let read = async || {
            let client = Client::new(self.config());
            let applied = items(client.list_service_quotas().service_code(service).into_paginator().items().send(), "list the applied quotas").try_collect::<Vec<_>>();
            let defaults = items(client.list_aws_default_service_quotas().service_code(service).into_paginator().items().send(), "list the default quotas").try_collect::<Vec<_>>();
            let (applied, defaults) = join(applied, defaults).await;
            Ok::<_, ProviderError>(applied?.into_iter().chain(defaults?).unique_by(|quota| quota.quota_code.clone()).collect())
        };
        self.cache.get(service, read).await
    }
}
