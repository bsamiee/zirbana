use std::collections::BTreeSet;

use futures::TryStreamExt;
use futures::future::join_all;
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_dns_v1::model::change::Status;
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use uuid::Uuid;
use zirbana_accounts::google::{Client, optional};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{CreatedZone, FoundZone, Visibility, Zone, ZoneIdentity, ZoneProvider, named};
use crate::changes::{Capabilities, ChangeId, Concurrency, ProviderRecord, RecordChange, RecordProvider, exact_rows, keep_native, remote_key};
use crate::errors::DnsError;
use crate::records::presentation::{exact_set, presentation};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    client: Client,
    project: String,
    managed_zone: String,
}

impl Zones {
    #[must_use]
    pub const fn new(client: Client, project: String, managed_zone: String) -> Self { Self { client, project, managed_zone } }

    async fn managed_zones(&self) -> Result<ManagedZones, ProviderError> { self.client.open(async |credentials| ManagedZones::builder().with_credentials(credentials).build().await).await }

    async fn describe(&self, domain: &str) -> Result<Option<(ManagedZone, Zone)>, DnsError> {
        let answer = self.managed_zones().await?.get().set_project(&self.project).set_managed_zone(&self.managed_zone).send().await;
        optional(answer, "read the Cloud DNS managed zone")?.map(|found| self.zone(domain, &found).map(|zone| (found, zone))).transpose()
    }

    fn zone(&self, domain: &str, found: &ManagedZone) -> Result<Zone, DnsError> {
        let missing = |field| ProviderError::Incomplete { provider: PROVIDER, resource: format!("{field} of managed zone {}", self.managed_zone) };
        named(domain, PROVIDER, found.dns_name.as_deref().ok_or_else(|| missing("the DNS name"))?)?;
        let id = found.id.map(|id| id.to_string());
        let name = found.name.clone().filter(|name| !name.is_empty()).or_else(|| id.clone()).ok_or_else(|| missing("the name"))?;
        (name == self.managed_zone || id.as_deref() == Some(self.managed_zone.as_str())).ok_or_else(|| DnsError::OtherZone {
            provider: PROVIDER,
            expected: self.managed_zone.clone(),
            actual: name.clone(),
        })?;
        let visibility = match &found.visibility {
            Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
            Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
            _ => None,
        };
        Ok(Zone::new(domain, ZoneIdentity::CloudDns { project: self.project.clone(), zone: name, id: found.id }, visibility, &found.name_servers))
    }
}

impl ZoneProvider for Zones {
    type Records = Records;

    async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError> {
        self.describe(domain).await.map(|found| found.map(|(held, zone)| FoundZone { zone, request: held.description.and_then(|description| description.parse().ok()) }))
    }

    async fn create(&self, domain: &str, request: Uuid) -> Result<CreatedZone, DnsError> {
        let client = self.managed_zones().await?;
        let name = absolute(domain).map_err(DnsError::protocol("encode the Cloud DNS zone name"))?.to_ascii();
        let serving =
            client.list().set_project(&self.project).set_dns_name(&name).by_item().into_stream().try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "look up the Cloud DNS domain"))?;
        serving.iter().all(|zone| zone.visibility == Some(managed_zone::Visibility::Private)).ok_or_else(|| DnsError::OccupiedZone(domain.to_owned()))?;
        let request = request.to_string();
        let body = ManagedZone::new().set_name(&self.managed_zone).set_dns_name(name).set_description(&request).set_visibility(managed_zone::Visibility::Public);
        let found = client
            .create()
            .set_project(&self.project)
            .set_body(body)
            .set_client_operation_id(request)
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(PROVIDER, "create a public Cloud DNS zone"))
            .map_err(ProviderError::mutation)?;
        let unconfirmed = |source: DnsError| ProviderError::sdk(PROVIDER, "identify the new Cloud DNS zone")(source).unconfirmed();
        let zone = self.zone(domain, &found).map_err(unconfirmed)?;
        (zone.visibility == Some(Visibility::Public)).ok_or_else(|| unconfirmed(DnsError::OccupiedZone(domain.to_owned())))?;
        Ok(CreatedZone { zone, change: None })
    }

    async fn open(&self, domain: &str) -> Result<(Zone, Records), DnsError> {
        let (held, zone) = self.describe(domain).await?.ok_or_else(|| DnsError::MissingZone(domain.to_owned()))?;
        let (record_sets, changes) = futures::join!(
            self.client.open(async |credentials| ResourceRecordSets::builder().with_credentials(credentials).build().await),
            self.client.open(async |credentials| Changes::builder().with_credentials(credentials).build().await)
        );
        let managed_zone = held.id.map_or_else(|| self.managed_zone.clone(), |id| id.to_string());
        Ok((zone, Records { record_sets: record_sets?, changes: changes?, project: self.project.clone(), zone: managed_zone }))
    }
}

pub(crate) struct Records {
    record_sets: ResourceRecordSets,
    changes: Changes,
    project: String,
    zone: String,
}

impl RecordProvider for Records {
    type Native = ResourceRecordSet;
    const CAPABILITIES: Capabilities = Capabilities { concurrency: Concurrency::ConditionalBatch, proxies: false, marks_records: false, unsupported: &[] };

    async fn list(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ProviderRecord<ResourceRecordSet>>, DnsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let lists =
            names.into_iter().map(|name| self.record_sets.list().set_project(&self.project).set_managed_zone(&self.zone).set_name(name.to_ascii()).by_item().into_stream().try_collect::<Vec<_>>());
        let rows = join_all(lists).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| {
                let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::sdk(PROVIDER, "identify a Cloud DNS record set")("missing name or type"))?;
                remote_key(name, kind)
            },
            |row, key| {
                let value = exact_set(key, row.routing_policy.is_none(), row.ttl.and_then(|ttl| u32::try_from(ttl).ok()), row.rrdatas.iter().map(String::as_str))?;
                Ok((value, None, None))
            },
        )
    }

    async fn status(&self, change: &ChangeId) -> Result<Progress, DnsError> {
        let ChangeId::CloudDns(id) = change else { return Ok(Progress::Expired) };
        let answer = self.changes.get().set_project(&self.project).set_managed_zone(&self.zone).set_change_id(id).send().await;
        match answer.map_err(ProviderError::sdk(PROVIDER, "read the Cloud DNS change"))?.status {
            Some(Status::Done) => Ok(Progress::Finished),
            Some(Status::Pending) => Ok(Progress::Pending),
            status => Err(ProviderError::sdk(PROVIDER, "read the Cloud DNS change")(format!("{id} reported {status:?}")).into()),
        }
    }

    async fn change(&self, changes: &[RecordChange], held: Vec<ProviderRecord<ResourceRecordSet>>, _: &str) -> Result<Vec<ChangeId>, DnsError> {
        let deletes = keep_native(changes, held);
        let creates = changes
            .iter()
            .filter_map(RecordChange::desired)
            .map(|set| {
                let ttl = set.ttl().seconds(set.key())?;
                let ttl = i32::try_from(ttl).map_err(ProviderError::sdk(PROVIDER, "encode the Cloud DNS TTL"))?;
                Ok::<_, DnsError>(ResourceRecordSet::new().set_name(set.key().name.to_ascii()).set_type(set.key().kind.to_string()).set_ttl(ttl).set_rrdatas(set.values().iter().map(presentation)))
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
            .map_err(ProviderError::sdk(PROVIDER, "change Cloud DNS record sets"))
            .map_err(ProviderError::mutation)?;
        let id = result.id.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the Cloud DNS change")("missing change receipt").unconfirmed())?;
        Ok(vec![ChangeId::CloudDns(id)])
    }
}
