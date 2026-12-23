use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::join_all;
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_dns_v1::model::change::Status;
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use hickory_resolver::proto::rr::RecordType;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Client, optional, write_error};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Visibility, Zone, ZoneProvider, named};
use crate::changes::{ObservedRecord, RecordChange, RecordSupport, observations};
use crate::errors::DnsError;
use crate::records::presentation::{NativeSet, native_sets, parse_native};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    pub client: Client,
    pub project: String,
    pub managed_zone: String,
}

#[async_trait(?Send)]
impl ZoneProvider for Zones {
    fn support(&self) -> RecordSupport { RecordSupport { conditional: true, ..RecordSupport::default() } }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        let answer = self.managed_zones().await?.get().set_project(&self.project).set_managed_zone(&self.managed_zone).send().await;
        let found = optional(answer, "read the Cloud DNS managed zone")?;
        Ok(found.map(|held| self.zone(domain, &held).map(|zone| (zone, held.description.and_then(|description| description.parse().ok())))).transpose()?)
    }

    async fn create(&self, domain: &str, request: Uuid) -> Result<(Zone, Option<Operation>), DnsError> {
        let client = self.managed_zones().await?;
        let name = absolute(domain)?.to_ascii();
        let serving = client.list().set_project(&self.project).set_dns_name(&name).by_item().into_stream().try_collect::<Vec<_>>().await;
        let is_free = serving.map_err(ProviderError::sdk(PROVIDER, "look up the Cloud DNS domain"))?.iter().all(|zone| zone.visibility == Some(managed_zone::Visibility::Private));
        is_free.ok_or_else(|| DnsError::refused(domain, "the project already has a public zone for it"))?;
        let body = ManagedZone::new().set_name(&self.managed_zone).set_dns_name(name).set_description(request).set_visibility(managed_zone::Visibility::Public);
        let creation = client.create().set_project(&self.project).set_body(body).set_client_operation_id(request).with_idempotency(true);
        let made = creation.send().await.map_err(write_error("create a public Cloud DNS zone"))?;
        Ok((self.zone(domain, &made).map_err(ProviderError::unconfirmed)?, None))
    }

    async fn records(&self, zone: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
        let client = self.client.open(async |credentials| ResourceRecordSets::builder().with_credentials(credentials).build().await).await?;
        let names = keys.iter().map(|key| key.name.to_ascii()).collect::<BTreeSet<_>>();
        let lists = names.into_iter().map(|name| client.list().set_project(&self.project).set_managed_zone(&zone.id).set_name(name).by_item().into_stream().try_collect::<Vec<_>>());
        let rows = join_all(lists).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))?;
        observations(
            rows.into_iter().flatten(),
            keys,
            |row| {
                let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.domain))?;
                Ok(RecordKey { name: absolute(name)?, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let ttl = row.ttl.and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, key));
                let value = row.routing_policy.is_none().then(|| parse_native(key, ttl?, row.rrdatas.iter().map(String::as_str))).transpose()?.flatten();
                Ok((value, None, json!(row.rrdatas)))
            },
        )
    }

    async fn change(&self, zone: &Zone, changes: &[RecordChange], held: &[ObservedRecord], _: &str) -> Result<Vec<Operation>, DnsError> {
        let native = |NativeSet { key, ttl, data }: NativeSet| {
            let ttl = i32::try_from(ttl).map_err(ProviderError::sdk(PROVIDER, "encode the Cloud DNS TTL"))?;
            Ok::<_, DnsError>(ResourceRecordSet::new().set_name(key.name.to_ascii()).set_type(key.kind.to_string()).set_ttl(ttl).set_rrdatas(data))
        };
        let (deleted, created) = native_sets(changes, held)?;
        let deletions = deleted.into_iter().map(native).collect::<Result<Vec<_>, _>>()?;
        let additions = created.into_iter().map(native).collect::<Result<Vec<_>, _>>()?;
        let request = self.changes().await?.create().set_project(&self.project).set_managed_zone(&zone.id).set_body(Change::new().set_deletions(deletions).set_additions(additions));
        let change = request.send().await.map_err(write_error("change Cloud DNS record sets"))?;
        let id = change.id.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?;
        Ok(vec![Operation::new(PROVIDER, id.into())])
    }

    async fn status(&self, zone: &Zone, operation: &Operation) -> Result<Progress, DnsError> {
        let id = operation.receipt::<String>(PROVIDER)?;
        let answer = self.changes().await?.get().set_project(&self.project).set_managed_zone(&zone.id).set_change_id(&id).send().await;
        match optional(answer, "read the Cloud DNS change")?.map(|change| change.status) {
            None => Ok(Progress::Expired),
            Some(Some(Status::Done)) => Ok(Progress::Finished),
            Some(Some(Status::Pending)) => Ok(Progress::Pending),
            Some(status) => Err(ProviderError::sdk(PROVIDER, "read the Cloud DNS change")(format!("{id} reported {status:?}")).into()),
        }
    }
}

impl Zones {
    async fn managed_zones(&self) -> Result<ManagedZones, ProviderError> { self.client.open(async |credentials| ManagedZones::builder().with_credentials(credentials).build().await).await }

    async fn changes(&self) -> Result<Changes, ProviderError> { self.client.open(async |credentials| Changes::builder().with_credentials(credentials).build().await).await }

    fn zone(&self, domain: &str, found: &ManagedZone) -> Result<Zone, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, format_args!("managed zone {}", self.managed_zone));
        named(domain, PROVIDER, found.dns_name.as_deref().ok_or_else(missing)?)?;
        let visibility = match &found.visibility {
            Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
            Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
            _ => None,
        };
        let id = found.id.ok_or_else(missing)?.to_string();
        Ok(Zone { account: Some(self.project.clone()), visibility, ..Zone::new(domain, Some(PROVIDER), id, &found.name_servers) })
    }
}
