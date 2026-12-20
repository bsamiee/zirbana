use std::collections::BTreeSet;

use futures::TryStreamExt;
use google_cloud_dns_v1::client::{Changes, ResourceRecordSets};
use google_cloud_dns_v1::model::{Change, ManagedZone, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use uuid::Uuid;
use zirbana_document::dns::GoogleDnsZone;

use super::records::{Live, exact_rows, exact_set, keep_native, presentation, remote_key};
use super::zones::Located;
use super::{Authority, ChangeId, ChangeStatus, Concurrency, Edit, Observation, RecordKey, Visibility, absolute, confirmed, failed, observed};
use crate::error::VendorsError;

const PROVIDER: &str = "Google Cloud DNS";

pub(super) struct Google {
    records: ResourceRecordSets,
    changes: Changes,
    project: String,
    zone: String,
}

pub(super) async fn google(zone: &GoogleDnsZone, credential: std::sync::Arc<crate::google::Session>) -> Result<(Observation, Google), VendorsError> {
    let client = credential.dns_zones().await?;
    let found = client.get().set_project(&zone.project).set_managed_zone(&zone.managed_zone).send().await.map_err(failed(&zone.id, "read the Cloud DNS managed zone"))?;
    let (observation, identity) = google_observation(zone, &found)?;
    let (records_result, changes_result) = futures::join!(credential.dns_records(), credential.dns_changes());
    let records = records_result?;
    let changes = changes_result?;
    Ok((observation, Google { records, changes, project: zone.project.clone(), zone: identity }))
}

fn google_observation(zone: &GoogleDnsZone, found: &ManagedZone) -> Result<(Observation, String), VendorsError> {
    let domain = found.dns_name.as_deref().ok_or_else(|| VendorsError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "DNS name" })?;
    confirmed(&zone.id, PROVIDER, domain)?;
    let id = found.id.map(|id| id.to_string());
    let scope = found
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .or_else(|| id.clone())
        .ok_or_else(|| VendorsError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "managed zone name or ID" })?;
    (scope == zone.managed_zone || id.as_deref() == Some(zone.managed_zone.as_str())).then_some(()).ok_or_else(|| VendorsError::Locator {
        provider: PROVIDER,
        zone: zone.id.clone(),
        expected: zone.managed_zone.clone(),
        actual: scope.clone(),
    })?;
    let visibility = match &found.visibility {
        Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
        Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
        _ => None,
    };
    let identity = id.unwrap_or_else(|| scope.clone());
    let authority = Authority::Google { project: zone.project.clone(), zone: scope, native_id: found.id };
    Ok((observed(&zone.id, authority, visibility, &found.name_servers), identity))
}

pub(super) async fn locate_google(zone: &GoogleDnsZone, credential: std::sync::Arc<crate::google::Session>) -> Result<Option<Located>, VendorsError> {
    let client = credential.dns_zones().await?;
    let chosen = client.get().set_project(&zone.project).set_managed_zone(&zone.managed_zone).send().await;
    match chosen {
        Ok(found) => {
            let (observation, identity) = google_observation(zone, &found)?;
            (observation.visibility == Some(Visibility::Public)).then_some(()).ok_or_else(|| VendorsError::OccupiedZone(zone.id.clone()))?;
            let resolved = GoogleDnsZone { managed_zone: identity, ..zone.clone() };
            Ok(Some(Located { zone: zirbana_document::dns::Zone::Google(resolved), observation, operation: found.description.and_then(|description| description.parse().ok()) }))
        }
        Err(source) => match super::records::failed("find a public Cloud DNS zone", source) {
            error if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => {
                let name = absolute(zone.id.domain.as_ref()).map_err(|failure| super::records::failed("address the Cloud DNS zone", failure))?;
                let existing = client
                    .list()
                    .set_project(&zone.project)
                    .set_dns_name(name.to_ascii())
                    .by_item()
                    .into_stream()
                    .try_collect::<Vec<_>>()
                    .await
                    .map_err(|failure| super::records::failed("look up the Cloud DNS domain", failure))?;
                existing.iter().all(|candidate| candidate.visibility == Some(managed_zone::Visibility::Private)).then_some(None).ok_or_else(|| VendorsError::OccupiedZone(zone.id.clone()))
            }
            error => Err(error),
        },
    }
}

pub(super) async fn create_google(zone: &GoogleDnsZone, credential: std::sync::Arc<crate::google::Session>, operation: Uuid) -> Result<(zirbana_document::dns::Zone, Observation), VendorsError> {
    let client = credential.dns_zones().await?;
    let dns_name = absolute(zone.id.domain.as_ref()).map_err(|source| super::records::failed("encode the Cloud DNS zone name", source))?;
    let operation = operation.to_string();
    let body = ManagedZone::new().set_name(&zone.managed_zone).set_dns_name(dns_name.to_ascii()).set_description(&operation).set_visibility(managed_zone::Visibility::Public);
    let found = client
        .create()
        .set_project(&zone.project)
        .set_body(body)
        .set_client_operation_id(operation)
        .with_idempotency(true)
        .send()
        .await
        .map_err(crate::error::sdk(crate::account::Provider::Google, "create a public Cloud DNS zone"))
        .map_err(VendorsError::mutation)?;
    let (observation, identity) = google_observation(zone, &found).map_err(VendorsError::unconfirmed)?;
    match observation.visibility {
        Some(Visibility::Public) => Ok((zirbana_document::dns::Zone::Google(GoogleDnsZone { managed_zone: identity, ..zone.clone() }), observation)),
        Some(Visibility::Private) => Err(VendorsError::OccupiedZone(zone.id.clone()).unconfirmed()),
        None => Err(VendorsError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "public visibility" }.unconfirmed()),
    }
}

impl Google {
    pub(super) async fn status(&self, id: &str) -> Result<ChangeStatus, VendorsError> {
        let change =
            self.changes.get().set_project(&self.project).set_managed_zone(&self.zone).set_change_id(id).send().await.map_err(|source| super::records::failed("read the Cloud DNS change", source))?;
        Ok(match change.status {
            Some(google_cloud_dns_v1::model::change::Status::Pending) => ChangeStatus::Pending,
            Some(google_cloud_dns_v1::model::change::Status::Done) => ChangeStatus::Committed,
            _ => ChangeStatus::Unknown,
        })
    }
}

impl super::Driver for Google {
    type Native = google_cloud_dns_v1::model::ResourceRecordSet;
    const CONCURRENCY: Concurrency = Concurrency::ConditionalBatch;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, VendorsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let lists = names.into_iter().map(|name| self.records.list().set_project(&self.project).set_managed_zone(&self.zone).set_name(name.to_ascii()).by_item().into_stream().try_collect::<Vec<_>>());
        let rows = futures::future::join_all(lists).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(|source| super::records::failed("list Cloud DNS record sets", source))?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| {
                let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| super::records::failed("identify a Cloud DNS record set", "missing name or type"))?;
                remote_key(name, kind)
            },
            |row, key| {
                let value = exact_set(key, row.routing_policy.is_none(), row.ttl.and_then(|ttl| u32::try_from(ttl).ok()), row.rrdatas.iter().map(String::as_str))?;
                Ok((value, None, None))
            },
        )
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, _: &str) -> Result<Vec<ChangeId>, VendorsError> {
        let deletes = keep_native(edits, live);
        let creates = edits
            .iter()
            .filter_map(Edit::desired)
            .map(|set| {
                let ttl = set.ttl().seconds(set.key())?;
                let ttl = i32::try_from(ttl).map_err(|source| super::records::failed("encode the Cloud DNS TTL", source))?;
                Ok::<_, VendorsError>(Self::Native::new().set_name(set.key().name.to_ascii()).set_type(set.key().kind.to_string()).set_ttl(ttl).set_rrdatas(set.values().iter().map(presentation)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result = self
            .changes
            .create()
            .set_project(&self.project)
            .set_managed_zone(&self.zone)
            .set_body(Change::new().set_deletions(deletes).set_additions(creates))
            .send()
            .await
            .map_err(crate::error::sdk(crate::account::Provider::Google, "change Cloud DNS record sets"))
            .map_err(VendorsError::mutation)?;
        let id = result.id.filter(|id| !id.is_empty()).ok_or_else(|| super::records::failed("identify the Cloud DNS change", "missing change receipt").unconfirmed())?;
        Ok(vec![ChangeId::CloudDns(id)])
    }
}
