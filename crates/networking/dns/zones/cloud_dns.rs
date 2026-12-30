use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{Stream, StreamExt, TryStreamExt, future::join, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, Projects, ResourceRecordSets};
use google_cloud_dns_v1::model::managed_zone_dns_sec_config::State;
use google_cloud_dns_v1::model::{self, Change, ManagedZone, RRSetRoutingPolicy, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use hickory_resolver::proto::rr::{Name, RecordType};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Project, Service, items, optional, write_error};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier};

use super::changes::{check_unused, submit_changes};
use super::native_sets::{NativeSet, check_requests, native_sets};
use super::orders::{create_once, find_owned_zone};
use super::record_sets::list_record_sets;
use super::{ApexTtls, Content, Record, Routing, Visibility, Zone, ZoneProvider};
use crate::capabilities::{Capabilities, Capacity, NativeChange, Quota, RequestLimits, SetLimits, TtlLimits};
use crate::errors::DnsError;
use crate::records::{RecordChange, RecordKey, RecordSet, presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const CAPABILITIES: Capabilities = Capabilities {
    types: &[
        RecordType::A,
        RecordType::AAAA,
        RecordType::CAA,
        RecordType::CNAME,
        RecordType::DS,
        RecordType::HTTPS,
        RecordType::MX,
        RecordType::NAPTR,
        RecordType::NS,
        RecordType::PTR,
        RecordType::SRV,
        RecordType::SSHFP,
        RecordType::SVCB,
        RecordType::TLSA,
        RecordType::TXT,
    ],
    marked_types: &[],
    ttl: TtlLimits { minimum: 0, lowest: 0, maximum: None, automatic: false },
    set: SetLimits { values: None, texts: None, name_servers: None, characters: None, value_characters: None },
    proxies: false,
    flattens_cnames: false,
    separate_records: false,
};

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
        check_unused(self, zone).await?;
        let request = self.client.open(ManagedZones::builder()).await?.delete().set_project(&self.id).set_managed_zone(&zone.identity.immutable).with_idempotency(false);
        optional(request.send().await, "delete the Cloud DNS zone").map(|_| None).map_err(ProviderError::mutation)
    }
}

async fn read_zone(project: &Project, name: &str) -> Result<Option<ManagedZone>, ProviderError> {
    let answer = project.client.open(ManagedZones::builder()).await?.get().set_project(&project.id).set_managed_zone(name).send().await;
    optional(answer, "read the Cloud DNS managed zone")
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

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Project {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> { zones(self, Some(apex)) }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError> {
        let id = &zone.identity.immutable;
        let (quota, native) = join(quota(self), read_zone(self, id)).await;
        let (quota, native) = (quota?, native?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?);
        let (set, request) = limits(&quota);
        let state = native.dnssec_config.and_then(|signing| signing.state);
        Ok(Capacity {
            capabilities: Capabilities { set, ..CAPABILITIES },
            quota: Quota { limit: size(quota.rrsets_per_managed_zone), used: None },
            request,
            protected: BTreeSet::new(),
            is_signed: state.is_some_and(|state| state != State::Off),
        })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let names = keys.map(|keys| keys.iter().map(|key| &key.name).collect());
        let client = self.client.open(ResourceRecordSets::builder()).await?;
        let rows = |name: Option<&Name>| rows(&client, self, &zone.identity.immutable, name);
        let rows = list_record_sets(self.limits(), names, 100, rows(None), async |name| rows(Some(name)).try_collect::<Vec<_>>().await).await?;
        let observe = |row: ResourceRecordSet| {
            let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
            let is_alias = kind == "ALIAS";
            let key = RecordKey::from_provider(&apex, name, if is_alias { RecordType::ANAME.into() } else { kind }, PresentationFormat::ZONE)?;
            let content = match &row.routing_policy {
                Some(policy) => Content::Routed(routing(policy)),
                None if is_alias => Content::Alias { target: row.rrdatas.concat() },
                None => RecordSet::from_provider(&key, row.ttl, row.rrdatas.iter().map(|text| PresentationFormat::ZONE.parse(&key, text))).into(),
            };
            let native = if row.routing_policy.is_some() { json!(row) } else { json!(row.rrdatas) };
            Ok(Record::observe(key, None, content, native))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], _: Option<Uuid>) -> Result<Vec<Operation>, DnsError> {
        let native = |NativeSet { key, ttl, texts }: NativeSet<'_>| {
            ResourceRecordSet::new().set_name(PresentationFormat::ZONE.name(&key.name)).set_type(key.kind.to_string()).set_ttl(ttl.cast_signed()).set_rrdatas(texts)
        };
        let (set_limits, request_limits) = limits(&quota(self).await?);
        let mut desired = changes.iter().filter_map(|change| change.desired.as_ref());
        desired.try_for_each(|set| set_limits.check(set).map_err(|reason| DnsError::Unsupported { key: set.key().clone(), reason, source: None }))?;
        let (deletions, additions) = native_sets(changes, previous, PresentationFormat::ZONE)?;
        let deletions = deletions.into_iter().map(|set| NativeChange { key: set.key, size: set.size(0, 1), native: Change::new().set_deletions([native(set)]) });
        let additions = additions.into_iter().map(|set| NativeChange { key: set.key, size: set.size(1, 0), native: Change::new().set_additions([native(set)]) });
        let changes = deletions.chain(additions).collect::<Vec<_>>();
        check_requests(&changes, request_limits)?;
        let client = self.client.open(Changes::builder()).await?;
        submit_changes(self.limits(), [request_limits.batches(changes, |_| ()).map(|changes| submit(self, &client, &zone.identity.immutable, changes))]).await
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> {
        let ttls = apex_sets(self, zone).await?.into_iter().map(|(kind, ttl, _)| (kind, ttl));
        ApexTtls::longest(&zone.observed.domain, ttls)
    }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError> {
        let sets = apex_sets(self, zone).await?.into_iter().filter_map(|(kind, current, set)| Some((ttls.change(kind, current)?, set.set_signature_rrdatas(Vec::<String>::new()))));
        let changes = sets.map(|(ttl, set)| Change::new().set_additions([set.clone().set_ttl(ttl.cast_signed())]).set_deletions([set])).collect::<Vec<_>>();
        let client = self.client.open(Changes::builder()).await?;
        submit_changes(self.limits(), [(!changes.is_empty()).then(|| submit(self, &client, &zone.identity.immutable, changes))]).await
    }
}

fn rows(client: &ResourceRecordSets, project: &Project, zone: &str, name: Option<&Name>) -> impl Stream<Item = Result<ResourceRecordSet, ProviderError>> + use<> {
    let request = client.list().set_project(&project.id).set_managed_zone(zone).set_or_clear_name(name.map(|name| PresentationFormat::ZONE.name(name)));
    items(request.by_item()).map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))
}

async fn apex_sets(project: &Project, zone: &Observation<Zone>) -> Result<Vec<(RecordType, u32, ResourceRecordSet)>, DnsError> {
    let (client, apex) = (project.client.open(ResourceRecordSets::builder()).await?, zone.observed.apex()?);
    let sets = rows(&client, project, &zone.identity.immutable, Some(&apex)).try_collect::<Vec<_>>().await?;
    let lasting = |set: ResourceRecordSet| {
        let kind = set.r#type.as_deref()?.parse::<RecordType>().ok()?;
        Some((kind, u32::try_from(set.ttl?).ok()?, set))
    };
    Ok(sets.into_iter().filter_map(lasting).collect())
}

async fn submit(project: &Project, client: &Changes, zone: &str, changes: Vec<Change>) -> Result<Option<Operation>, ProviderError> {
    let (deletions, additions): (Vec<_>, Vec<_>) = changes.into_iter().map(|change| (change.deletions, change.additions)).unzip();
    let body = Change::new().set_deletions(deletions.into_iter().flatten()).set_additions(additions.into_iter().flatten());
    let change = client.create().set_project(&project.id).set_managed_zone(zone).set_body(body).send().await.map_err(write_error("change Cloud DNS record sets"))?;
    project.submitted(&Service::Dns { zone: zone.to_owned() }, change.id).map(Some)
}

fn routing(policy: &RRSetRoutingPolicy) -> Routing {
    let policies = [(policy.primary_backup.is_some(), Routing::Failover), (policy.geo.is_some(), Routing::Geolocation), (policy.wrr.is_some(), Routing::Weighted)];
    policies.into_iter().find_map(|(is_stated, routing)| is_stated.then_some(routing)).unwrap_or(Routing::Other)
}

// --- [LIMITS]

async fn quota(project: &Project) -> Result<model::Quota, ProviderError> {
    let read = async || {
        let request = project.client.open(Projects::builder()).await?.get().set_project(&project.id);
        request.send().await.map(|native| native.quota.unwrap_or_default()).map_err(ProviderError::sdk(PROVIDER, "read the Cloud DNS quotas of the project"))
    };
    project.client.cache.get(&project.id, read).await
}

fn limits(quota: &model::Quota) -> (SetLimits, RequestLimits) {
    let set = SetLimits { values: size(quota.resource_records_per_rrset), name_servers: size(quota.nameservers_per_delegation), ..SetLimits::default() };
    let request =
        RequestLimits { additions: size(quota.rrset_additions_per_change), deletions: size(quota.rrset_deletions_per_change), values: None, characters: size(quota.total_rrdata_size_per_change) };
    (set, request)
}

fn size(limit: Option<i32>) -> Option<usize> { limit.and_then(|size| usize::try_from(size).ok()) }
