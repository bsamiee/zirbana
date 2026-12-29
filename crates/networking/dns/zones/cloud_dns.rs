use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, Projects, ResourceRecordSets};
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use hickory_resolver::proto::rr::Name;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Project, Service, items, optional, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Submission, Supplier};

use super::record_requests::{Limits, list_record_sets, record_names, record_set_batches, submit_changes};
use super::{Visibility, Zone, ZoneProvider, create_once, find_owned_zone, unused};
use crate::changes::{Record, RecordChange};
use crate::records::{RecordKey, RecordSet};
use crate::{errors::DnsError, records::presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Zone> for Project {
    fn list(&self) -> Discovery<'_, Zone> { zones(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(name) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        let answer = self.client.open(ManagedZones::builder()).await?.get().set_project(&self.id).set_managed_zone(name).send().await;
        optional(answer, "read the Cloud DNS managed zone")?.map(|native| observed(self, &native)).transpose()
    }

    async fn find_order(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { find_owned_zone(self, domain, owner).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        create_once(self, domain, owner, async |apex| {
            let name = Owner::name("zone", owner);
            let body = ManagedZone::new().set_name(&name).set_dns_name(PresentationFormat::ZONE.name(&apex)).set_description(format!("Records of {domain}"));
            let body = body.set_labels([(Owner::KEY, owner.to_string())]).set_visibility(managed_zone::Visibility::Public);
            let request = self.client.open(ManagedZones::builder()).await?.create().set_project(&self.id).set_body(body).set_client_operation_id(owner);
            request.send().await.map(|_| Submission::new(name, None)).map_err(write_error("create a public Cloud DNS zone"))
        })
        .await
    }

    async fn mark(&self, zone: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let mark = ManagedZone::new().set_labels([(Owner::KEY, owner.to_string())]);
        let request = self.client.open(ManagedZones::builder()).await?.patch().set_project(&self.id).set_managed_zone(&zone.identity.immutable).set_body(mark);
        let operation = request.send().await.map_err(write_error("mark the owner of the Cloud DNS zone"))?;
        self.submitted(&Service::ManagedZone { zone: zone.identity.immutable.clone() }, operation.id).map(Some)
    }

    async fn delete(&self, zone: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, zone).await?;
        let request = self.client.open(ManagedZones::builder()).await?.delete().set_project(&self.id).set_managed_zone(&zone.identity.immutable).with_idempotency(false);
        optional(request.send().await, "delete the Cloud DNS zone").map(|_| None).map_err(ProviderError::mutation)
    }
}

#[async_trait]
impl ZoneProvider for Project {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> { zones(self, Some(apex)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (client, apex) = (self.client.open(ResourceRecordSets::builder()).await?, zone.observed.apex()?);
        let rows = |name: Option<&Name>| {
            let request = client.list().set_project(&self.id).set_managed_zone(&zone.identity.immutable).set_or_clear_name(name.map(|name| PresentationFormat::ZONE.name(name)));
            items(request.by_item()).map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))
        };
        let rows = list_record_sets(keys.map(record_names), 100, rows(None), async |name| rows(Some(name)).try_collect::<Vec<_>>().await).await?;
        let observe = |row: ResourceRecordSet| {
            let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
            let key = RecordKey::from_provider(&apex, name, kind, PresentationFormat::ZONE)?;
            let value = row.routing_policy.is_none().then(|| RecordSet::from_provider(&key, row.ttl, row.rrdatas.iter().map(|text| PresentationFormat::ZONE.parse(&key, text))));
            let native = if row.routing_policy.is_some() { json!(row) } else { json!(row.rrdatas) };
            Ok(Record::observe(key, None, value, native))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let native = |(key, ttl, texts): (&RecordKey, u32, Vec<String>)| {
            ResourceRecordSet::new().set_name(PresentationFormat::ZONE.name(&key.name)).set_type(key.kind.to_string()).set_ttl(ttl.cast_signed()).set_rrdatas(texts)
        };
        let (client, id) = (self.client.open(Changes::builder()).await?, &zone.identity.immutable);
        let missing = || ProviderError::incomplete(PROVIDER, format_args!("DNS quotas for project {}", self.id));
        let quota = self
            .client
            .cache
            .get(&self.id, async || {
                let project = self.client.open(Projects::builder()).await?.get().set_project(&self.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read Cloud DNS change quotas"))?;
                project.quota.ok_or_else(missing)
            })
            .await?;
        let limit = |value: Option<i32>| value.and_then(|size| usize::try_from(size).ok()).ok_or_else(missing);
        let limits =
            Limits { additions: limit(quota.rrset_additions_per_change)?, deletions: limit(quota.rrset_deletions_per_change)?, bytes: limit(quota.total_rrdata_size_per_change)?, ..Limits::UNLIMITED };
        let per_set = limit(quota.resource_records_per_rrset)?;
        let mut additions = changes.iter().filter_map(|change| change.desired.as_ref());
        additions.try_for_each(|set| (set.values().len() <= per_set).ok_or_else(|| DnsError::refused(set.key(), "the set exceeds the project's record limit")))?;
        let requests = record_set_batches(changes, previous, PresentationFormat::ZONE, limits)?.map(async |(deleted, created)| {
            let body = Change::new().set_deletions(deleted.into_iter().map(native)).set_additions(created.into_iter().map(native));
            let change = client.create().set_project(&self.id).set_managed_zone(id).set_body(body).send().await.map_err(write_error("change Cloud DNS record sets"))?;
            Ok(Some(self.submitted(&Service::Dns { zone: id.clone() }, change.id)?))
        });
        submit_changes([requests]).await
    }
}

fn zones<'zones>(account: &'zones Project, apex: Option<&'zones Name>) -> Discovery<'zones, Zone> {
    let listing = async move {
        let request = account.client.open(ManagedZones::builder()).await?.list().set_project(&account.id).set_or_clear_dns_name(apex.map(|apex| PresentationFormat::ZONE.name(apex)));
        Ok(items(request.by_item()).map(|zone| observed(account, &zone.map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS zones"))?)))
    };
    stream::once(listing).try_flatten().boxed()
}

fn observed(project: &Project, native: &ManagedZone) -> Result<Observation<Zone>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a managed zone"));
    let ((name, domain), id) = native.name.as_deref().zip(native.dns_name.as_deref()).zip(native.id).ok_or_else(missing)?;
    let visibility = match &native.visibility {
        Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
        Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
        _ => None,
    };
    let zone = Zone { account: Some(project.id.clone()), visibility, ..Zone::new(domain, Some(PROVIDER), &native.name_servers) };
    Ok(Observation::new(name, id.to_string(), Owner::among(native.labels.iter()), true, zone))
}
