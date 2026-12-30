use std::sync::Arc;

use futures::TryStreamExt;
use google_cloud_api_cloudquotas_v1::client::CloudQuotas;
use google_cloud_api_cloudquotas_v1::model::{DimensionsInfo, QuotaInfo};

use super::{PROVIDER, Project, items};
use crate::errors::ProviderError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    pub async fn service_quotas(&self, service: &str) -> Result<Arc<[QuotaInfo]>, ProviderError> {
        let parent = format!("projects/{}/locations/global/services/{service}", self.id);
        let read = async || {
            let quotas = self.client.open(CloudQuotas::builder()).await?;
            let listed = items(quotas.list_quota_infos().set_parent(&parent).by_item()).try_collect::<Vec<_>>().await;
            listed.map(Arc::from).map_err(ProviderError::sdk(PROVIDER, "list the limits of Cloud Quotas"))
        };
        self.client.cache.get(&parent, read).await
    }
}

pub fn applicable_limit<'quota>(quota: &'quota QuotaInfo, places: &[&str], covers: impl Fn(&str) -> bool) -> Option<&'quota DimensionsInfo> {
    let is_ours = |info: &&DimensionsInfo| {
        let is_covered = info.dimensions.iter().all(|(dimension, value)| match dimension.as_str() {
            "region" | "zone" => places.contains(&value.as_str()),
            _ => covers(value),
        });
        is_covered && (info.applicable_locations.is_empty() || info.applicable_locations.iter().any(|location| places.contains(&location.as_str())))
    };
    let precedence = |info: &&DimensionsInfo| (["region", "zone"].iter().any(|place| info.dimensions.contains_key(*place)), info.dimensions.len());
    quota.dimensions_infos.iter().filter(is_ours).max_by_key(precedence)
}
