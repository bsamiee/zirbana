use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, Projects, ResourceRecordSets};
use google_cloud_dns_v1::model::managed_zone_dns_sec_config::State;
use google_cloud_dns_v1::model::{self, Change, ManagedZone, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use hickory_resolver::proto::rr::{Name, RecordType};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Project, Service, items, optional, write_error};
use zirbana_accounts::{Condition, Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier};

use super::{Content, Record, Visibility, Zone, ZoneProvider, check_unused, create_once, list_record_sets, own_zone, policies};
use crate::capabilities::{Capabilities, Capacity, RequestLimits};
use crate::changes::Write;
use crate::errors::DnsError;
use crate::records::{RecordKey, RecordSet, presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const CAPABILITIES: Capabilities = Capabilities { transaction: Some(RequestLimits { .. }), .. };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { CAPABILITIES }

    fn list(&self) -> Discovery<'_, Zone> { zones(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(name) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        read_zone(self, name).await?.map(|native| observed(self, &native)).transpose()
    }

    async fn find_order(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { own_zone(self, domain, owner).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        create_once(self, domain, owner, async |apex| {
            let name = Owner::name("zone", owner);
            let body = ManagedZone::new().set_name(&name).set_dns_name(PresentationFormat::ZONE.name(&apex)).set_description(format!("Records of {domain}"));
            let body = body.set_labels([(Owner::KEY, owner.to_string())]).set_visibility(managed_zone::Visibility::Public);
            let request = self.client.open(ManagedZones::builder()).await?.create().set_project(&self.id).set_body(body).set_client_operation_id(owner);
            request.send().await.map(|_| Submission::new(name, ())).map_err(write_error("create a public Cloud DNS zone"))
        })
        .await
    }

    async fn mark(&self, zone: &Observation<Zone>, owner: Uuid) -> Result<Operation, ProviderError> {
        let mark = ManagedZone::new().set_labels([(Owner::KEY, owner.to_string())]);
        let request = self.client.open(ManagedZones::builder()).await?.patch().set_project(&self.id).set_managed_zone(&zone.identity.immutable).set_body(mark);
        let operation = request.send().await.map_err(write_error("mark the owner of the Cloud DNS zone"))?;
        self.submitted(&Service::ManagedZone { zone: zone.identity.immutable.clone() }, operation.id)
    }

    async fn delete(&self, zone: &Observation<Zone>, _: Uuid) -> Result<Operation, ProviderError> {
        check_unused(self, zone).await?;
        let request = self.client.open(ManagedZones::builder()).await?.delete().set_project(&self.id).set_managed_zone(&zone.identity.immutable).with_idempotency(false);
        request.send().await.map(|()| Operation::default()).map_err(write_error("delete the Cloud DNS zone"))
    }
}

async fn read_zone(project: &Project, name: &str) -> Result<Option<ManagedZone>, ProviderError> {
    let answer = project.client.open(ManagedZones::builder()).await?.get().set_project(&project.id).set_managed_zone(name).send().await;
    optional(answer, "read the Cloud DNS managed zone")
}

fn zones<'zones>(account: &'zones Project, apex: Option<&'zones Name>) -> Discovery<'zones, Zone> {
    let listing = async move {
        let request = account.client.open(ManagedZones::builder()).await?.list().set_project(&account.id).set_or_clear_dns_name(apex.map(|apex| PresentationFormat::ZONE.name(apex)));
        Ok(items(request.by_item()).map(|zone| observed(account, &zone?)))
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
    Ok(Observation::new(name, id.to_string(), Owner::among(native.labels.iter()), Condition::Ready, zone))
}

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Project {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> { zones(self, Some(apex)) }

    async fn current_capabilities(&self) -> Result<Capabilities, DnsError> { Ok(limited(&quota(self).await?)) }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError> {
        let id = &zone.identity.immutable;
        let (quota, native) = join(quota(self), read_zone(self, id)).await;
        let (quota, native) = (quota?, native?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?);
        let is_signed = native.dnssec_config.and_then(|signing| signing.state).is_some_and(|state| state != State::Off);
        Ok(Capacity { capabilities: limited(&quota), limit: size(quota.rrsets_per_managed_zone), is_signed, .. })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let names = keys.map(|keys| keys.iter().map(|key| &key.name).collect());
        let client = self.client.open(ResourceRecordSets::builder()).await?;
        let rows = |name: Option<&Name>| {
            let request = client.list().set_project(&self.id).set_managed_zone(&zone.identity.immutable).set_or_clear_name(name.map(|name| PresentationFormat::ZONE.name(name)));
            items(request.by_item())
        };
        let rows = list_record_sets(self.limits(), names, 100, rows(None), async |name| rows(Some(name)).try_collect::<Vec<_>>().await).await?;
        let observe = |row: ResourceRecordSet| {
            let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
            let is_alias = kind == "ALIAS";
            let key = RecordKey::from_provider(&apex, name, if is_alias { RecordType::ANAME.into() } else { kind }, PresentationFormat::ZONE)?;
            let ttl = row.ttl.and_then(|ttl| ttl.try_into().ok());
            let content = match &row.routing_policy {
                Some(policy) => Content::Routed { policies: policies(&json!(policy), &["kind"]) },
                None if is_alias => Content::Alias { target: row.rrdatas.concat() },
                None => RecordSet::from_provider(&key, ttl, row.rrdatas.iter().map(|text| PresentationFormat::ZONE.parse(&key, text))).into(),
            };
            Ok(Record::observe(None, kind, Record { key, ttl, content, native: json!(row) }))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn send(&self, zone: &Observation<Zone>, writes: &[Write<'_>], _: Option<Uuid>) -> Result<Operation, DnsError> {
        let deletions = writes.iter().filter_map(|write| write.current).map(native).collect::<Result<Vec<_>, _>>()?;
        let additions = writes.iter().filter_map(|write| write.desired.as_ref()).map(|set| {
            let RecordKey { name, kind } = set.key();
            let addition = ResourceRecordSet::new().set_name(PresentationFormat::ZONE.name(name)).set_type(kind.to_string());
            Ok(addition.set_ttl(set.seconds()?.cast_signed()).set_rrdatas(set.zone_values()))
        });
        let change = Change::new().set_deletions(deletions).set_additions(additions.collect::<Result<Vec<_>, DnsError>>()?);
        Ok(submit(self, &zone.identity.immutable, change).await?)
    }

    async fn set_ttl(&self, zone: &Observation<Zone>, row: &Observation<Record>, ttl: u32) -> Result<Operation, ProviderError> {
        let current = native(row)?;
        submit(self, &zone.identity.immutable, Change::new().set_additions([current.clone().set_ttl(ttl.cast_signed())]).set_deletions([current])).await
    }
}

fn native(row: &Observation<Record>) -> Result<ResourceRecordSet, ProviderError> {
    PROVIDER.decode::<ResourceRecordSet>(&row.observed.native).map(|set| set.set_signature_rrdatas(Vec::<String>::new()))
}

async fn submit(project: &Project, zone: &str, change: Change) -> Result<Operation, ProviderError> {
    let request = project.client.open(Changes::builder()).await?.create().set_project(&project.id).set_managed_zone(zone).set_body(change);
    let change = request.send().await.map_err(write_error("change Cloud DNS record sets"))?;
    project.submitted(&Service::Dns { zone: zone.to_owned() }, change.id)
}

// --- [LIMITS]

async fn quota(project: &Project) -> Result<model::Quota, ProviderError> {
    let read = async || {
        let request = project.client.open(Projects::builder()).await?.get().set_project(&project.id);
        request.send().await.map(|native| native.quota.unwrap_or_default()).map_err(ProviderError::sdk(PROVIDER, "read the Cloud DNS quotas of the project"))
    };
    project.client.cache.get(&project.id, read).await
}

fn limited(quota: &model::Quota) -> Capabilities {
    let most = |limit| size(limit).unwrap_or(usize::MAX);
    let transaction = RequestLimits { additions: most(quota.rrset_additions_per_change), deletions: most(quota.rrset_deletions_per_change), characters: most(quota.total_rrdata_size_per_change), .. };
    Capabilities { values: size(quota.resource_records_per_rrset), name_servers: size(quota.nameservers_per_delegation), transaction: Some(transaction), ..CAPABILITIES }
}

fn size(limit: Option<i32>) -> Option<usize> { limit.and_then(|size| usize::try_from(size).ok()) }
