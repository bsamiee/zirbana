use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_route53::config::retry::{RetryConfig, RetryMode};
use aws_sdk_route53::error::BuildError;
use aws_sdk_route53::operation::get_hosted_zone::GetHostedZoneOutput;
use aws_sdk_route53::types::{
    AzAffinityLocationType, Change, ChangeAction, ChangeBatch, DelegationSet, DnssecStatus, HostedZone, HostedZoneLimit, HostedZoneLimitType, LinkedService, ResourceRecord, ResourceRecordSet,
    ResourceRecordSetFailover, ResourceRecordSetRegion, ResourceTagSet, RrType, Tag, TagResourceType,
};
use aws_sdk_route53::{Client, config::Builder};
use futures::future::{BoxFuture, OptionFuture, join3};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, stream, stream::TryChunksError};
use hickory_resolver::proto::rr::{Name, RecordType};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, read_error, submitted, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Scope, Submission, Supplier, http::pages, present};

use super::changes::{check_unused, submit_changes};
use super::native_sets::{NativeSet, check_requests, native_sets};
use super::orders::{create_once, find_owned_zone};
use super::record_sets::list_record_sets;
use super::{ApexTtls, Content, Record, Routing, Visibility, Zone, ZoneProvider, is_authority};
use crate::capabilities::{Capabilities, Capacity, NativeChange, Quota, RequestLimits, SetLimits, TtlLimits};
use crate::errors::DnsError;
use crate::records::{RecordChange, RecordKey, RecordSet, presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const TAGGED_ZONES: usize = 10;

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
    set: SetLimits { values: Some(400), texts: None, name_servers: None, characters: None, value_characters: Some(4_000) },
    proxies: false,
    flattens_cnames: false,
    separate_records: false,
};

const REQUEST: RequestLimits = RequestLimits { additions: None, deletions: None, values: Some(1_000), characters: Some(32_000) };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { CAPABILITIES }

    fn list(&self) -> Discovery<'_, Zone> {
        let zones = items(client(self).list_hosted_zones().into_paginator().items().send(), "list Route 53 hosted zones");
        let batches = zones.map_ok(|zone| identifier(zone.id()).to_owned()).try_chunks(TAGGED_ZONES).map_err(|TryChunksError(_, error)| error);
        batches.and_then(|ids| zones_by_id(self, ids)).map_ok(|zones| stream::iter(zones.into_iter().map(Ok))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(zones_by_id(self, vec![identifier(id).to_owned()]).await?.pop()),
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Zone>::list(self)).await,
        }
    }

    async fn find_order(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { find_owned_zone(self, domain, owner).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        create_once(self, domain, owner, async |apex| {
            let request = writer(self).create_hosted_zone().name(PresentationFormat::OCTAL.name(&apex)).caller_reference(Owner::name("zone", owner));
            let answer = request.send().await.map_err(write_error("create a public Route 53 hosted zone"))?;
            let zone = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
            Ok(Submission::new(identifier(zone.id()), answer.change_info().map(submitted)))
        })
        .await
    }

    async fn mark(&self, zone: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = writer(self).change_tags_for_resource().resource_type(TagResourceType::Hostedzone).resource_id(&zone.identity.id);
        request.add_tags(Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).send().await.map(|_| None).map_err(write_error("mark the owner of the hosted zone"))
    }

    async fn delete(&self, zone: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_unused(self, zone).await?;
        let answer = present(writer(self).delete_hosted_zone().id(&zone.identity.id).send().await.map_err(write_error("delete the Route 53 hosted zone")))?;
        Ok(answer.and_then(|answer| answer.change_info).as_ref().map(submitted))
    }
}

#[async_trait]
impl ZoneProvider for Account {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        let named = async move {
            let client = client(self);
            let zones = pages(PROVIDER, (PresentationFormat::OCTAL.name(apex), None::<String>), async |(name, id)| {
                let page = client.list_hosted_zones_by_name().dns_name(name).set_hosted_zone_id(id).send().await.map_err(read_error("find a Route 53 hosted zone"))?;
                let next = page.next_dns_name.filter(|next| is_name(apex, next)).map(|next| (next, page.next_hosted_zone_id));
                Ok((page.hosted_zones, Ok(next)))
            });
            let public = zones.try_filter(|zone| ready(is_name(apex, zone.name()) && visibility(zone) != Some(Visibility::Private)));
            public.map_ok(|zone| identifier(zone.id()).to_owned()).try_collect::<Vec<_>>().await
        };
        let found = named.and_then(|ids| zones_by_id(self, ids));
        stream::once(found).map_ok(|zones| stream::iter(zones.into_iter().map(Ok))).try_flatten().boxed()
    }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError> {
        let (client, id, apex) = (client(self), &zone.identity.id, zone.observed.apex()?);
        let limit =
            async { client.get_hosted_zone_limit().hosted_zone_id(id).r#type(HostedZoneLimitType::MaxRrsetsByZone).send().await.map_err(read_error("read the record quota of the hosted zone")) };
        let is_public = zone.observed.visibility != Some(Visibility::Private);
        let signing = is_public.then(|| client.get_dnssec().hosted_zone_id(id).send().map_err(read_error("read whether the hosted zone is signed")));
        let protections = items(client.list_resource_record_set_protections().hosted_zone_id(id).into_paginator().items().send(), "list the protections of the hosted zone").try_collect::<Vec<_>>();
        let (limit, signing, protections) = join3(limit, OptionFuture::from(signing), protections).await;
        let (limit, signing) = (limit?, signing.transpose()?);
        let protected = protections?.into_iter().map(|entry| RecordKey::from_provider(&apex, entry.record_name(), entry.record_type().as_str(), PresentationFormat::OCTAL));
        let size = |count: i64| usize::try_from(count).ok();
        Ok(Capacity {
            capabilities: CAPABILITIES,
            quota: Quota { limit: limit.limit().map(HostedZoneLimit::value).and_then(size), used: size(limit.count()) },
            request: REQUEST,
            protected: protected.collect::<Result<_, _>>()?,
            is_signed: signing.as_ref().and_then(|answer| answer.status()).and_then(DnssecStatus::serve_signature).is_some_and(|status| status != "NOT_SIGNING"),
        })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (zone.identity.id.as_str(), zone.observed.apex()?);
        let rows = list_record_sets(self.limits(), keys.map(|keys| keys.iter().map(|key| &key.name).collect()), 300, rows(self, id, None), async |name| {
            rows(self, id, Some(name)).try_collect::<Vec<_>>().await
        })
        .await?;
        let observe = |row: ResourceRecordSet| {
            let key = RecordKey::from_provider(&apex, row.name(), row.r#type().as_str(), PresentationFormat::OCTAL)?;
            let texts = row.resource_records().iter().map(ResourceRecord::value);
            let content = match (routing(&row), row.alias_target()) {
                (Some(policy), _) => Content::Routed(policy),
                (None, Some(target)) => Content::Alias { target: target.dns_name().to_owned() },
                (None, None) => RecordSet::from_provider(&key, row.ttl(), texts.clone().map(|text| PresentationFormat::OCTAL.parse(&key, text))).into(),
            };
            let native = match &content {
                Content::Set(_) => texts.collect(),
                _ => json!({
                    "setIdentifier": row.set_identifier(), "ttl": row.ttl(), "values": texts.collect::<Vec<_>>(),
                    "aliasTarget": row.alias_target().map(|target| json!({
                        "dnsName": target.dns_name(), "hostedZoneId": target.hosted_zone_id(), "evaluateTargetHealth": target.evaluate_target_health(),
                    })),
                    "healthCheckId": row.health_check_id(), "trafficPolicyInstanceId": row.traffic_policy_instance_id(),
                    "weight": row.weight(), "region": row.region().map(ResourceRecordSetRegion::as_str), "failover": row.failover().map(ResourceRecordSetFailover::as_str),
                    "multiValueAnswer": row.multi_value_answer(),
                    "geoLocation": row.geo_location().map(|geo| json!({ "continentCode": geo.continent_code(), "countryCode": geo.country_code(), "subdivisionCode": geo.subdivision_code() })),
                    "geoProximityLocation": row.geo_proximity_location().map(|geo| json!({
                        "awsRegion": geo.aws_region(), "localZoneGroup": geo.local_zone_group(), "bias": geo.bias(),
                        "coordinates": geo.coordinates().map(|point| json!({ "latitude": point.latitude(), "longitude": point.longitude() })),
                    })),
                    "cidrRoutingConfig": row.cidr_routing_config().map(|config| json!({ "collectionId": config.collection_id(), "locationName": config.location_name() })),
                    "azAffinity": row.az_affinity().map(|affinity| json!({ "locationType": affinity.location_type().map(AzAffinityLocationType::as_str), "locationId": affinity.location_id() })),
                }),
            };
            Ok(Record::observe(key.clone(), row.set_identifier().map(|variant| format!("{key} {variant}")), content, native))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], _: Option<Uuid>) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.observed.apex()?;
        let native = |action: ChangeAction, NativeSet { key, ttl, texts }: NativeSet<'_>| {
            let records = texts.into_iter().map(|text| ResourceRecord::builder().value(text).build()).collect::<Result<Vec<_>, _>>()?;
            let row = ResourceRecordSet::builder().name(PresentationFormat::OCTAL.name(&key.name)).r#type(RrType::from(<&str>::from(key.kind))).ttl(ttl.into()).set_resource_records(Some(records));
            Change::builder().action(action).resource_record_set(row.build()?).build()
        };
        let (deletions, additions) = native_sets(changes, previous, PresentationFormat::OCTAL)?;
        let deletions = deletions.into_iter().filter(|set| !is_authority(&apex, set.key)).map(|set| (ChangeAction::Delete, set.size(0, 1), set));
        let additions = additions.into_iter().map(|set| if is_authority(&apex, set.key) { (ChangeAction::Upsert, set.size(1, 1), set) } else { (ChangeAction::Create, set.size(1, 0), set) });
        let changes = deletions.chain(additions).map(|(action, size, set)| Ok(NativeChange { key: set.key, size, native: native(action, set)? }));
        let changes = changes.collect::<Result<Vec<_>, BuildError>>().map_err(ProviderError::sdk(PROVIDER, "build a Route 53 DNS change"))?;
        check_requests(&changes, REQUEST)?;
        let client = writer(self);
        submit_changes(self.limits(), [REQUEST.batches(changes, |_| ()).map(|changes| submit(&client, &zone.identity.id, changes))]).await
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> {
        let ttls = apex_sets(self, zone).await?.into_iter().map(|(kind, ttl, _)| (kind, ttl));
        ApexTtls::longest(&zone.observed.domain, ttls)
    }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError> {
        let sets = apex_sets(self, zone).await?.into_iter().filter_map(|(kind, current, set)| Some((ttls.change(kind, current)?, set)));
        let changes = sets.map(|(ttl, mut set)| {
            set.ttl = Some(ttl.into());
            Change::builder().action(ChangeAction::Upsert).resource_record_set(set).build()
        });
        let changes = changes.collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "build a Route 53 DNS change"))?;
        let client = writer(self);
        submit_changes(self.limits(), [(!changes.is_empty()).then(|| submit(&client, &zone.identity.id, changes))]).await
    }
}

fn zones_by_id(account: &Account, ids: Vec<String>) -> BoxFuture<'_, Result<Vec<Observation<Zone>>, ProviderError>> {
    async move {
        let client = client(account);
        let read = async |id: String| present(client.get_hosted_zone().id(id).send().await.map_err(read_error("read the Route 53 hosted zone")));
        let zones = stream::iter(ids).map(read).buffered(account.limits().concurrency.get()).try_filter_map(|zone| ready(Ok(zone))).try_collect::<Vec<_>>().await?;
        let ids = zones.iter().filter_map(GetHostedZoneOutput::hosted_zone).map(|zone| identifier(zone.id()).to_owned()).collect::<Vec<_>>();
        let tags = if ids.is_empty() { Some(BTreeMap::new()) } else { tags(account, ids.clone()).await? };
        match tags {
            Some(tags) => zones.iter().map(|answer| observed(answer, &tags)).collect(),
            None if ids.len() == 1 => Ok(Vec::new()),
            None => stream::iter(ids).map(|id| zones_by_id(account, vec![id])).buffered(account.limits().concurrency.get()).try_concat().await,
        }
    }
    .boxed()
}

fn observed(answer: &GetHostedZoneOutput, tags: &BTreeMap<String, Vec<Tag>>) -> Result<Observation<Zone>, ProviderError> {
    let zone = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, "a hosted zone"))?;
    let id = identifier(zone.id());
    let name = PresentationFormat::OCTAL.parse_name(zone.name(), &Name::root()).map_err(ProviderError::sdk(PROVIDER, "read the name of the hosted zone"))?;
    let service = zone.linked_service().and_then(LinkedService::service_principal).map(|service| Owner::Other(service.to_owned()));
    let marks = tags.get(id).into_iter().flatten().filter_map(|tag| tag.key().zip(tag.value()));
    let owner = service.or_else(|| Owner::among_or(marks, || Owner::named("zone", zone.caller_reference())));
    let servers = answer.delegation_set().into_iter().flat_map(DelegationSet::name_servers);
    Ok(Observation::new(id, id, owner, true, Zone { visibility: visibility(zone), ..Zone::new(&PresentationFormat::ZONE.name(&name), Some(PROVIDER), servers) }))
}

fn visibility(zone: &HostedZone) -> Option<Visibility> { zone.config().map(|config| if config.private_zone() { Visibility::Private } else { Visibility::Public }) }

fn is_name(name: &Name, text: &str) -> bool { PresentationFormat::OCTAL.parse_name(text, &Name::root()).is_ok_and(|read| read == *name) }

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

// --- [REQUESTS]

fn client(account: &Account) -> Client { Client::from_conf(paced(account).build()) }

fn writer(account: &Account) -> Client { Client::from_conf(paced(account).retry_classifier(SafeMutationRetries).build()) }

fn paced(account: &Account) -> Builder {
    let retries = account.config().retry_config().cloned().unwrap_or_else(RetryConfig::standard);
    Builder::from(account.config()).retry_config(retries.with_retry_mode(RetryMode::Adaptive))
}

async fn tags(account: &Account, ids: Vec<String>) -> Result<Option<BTreeMap<String, Vec<Tag>>>, ProviderError> {
    let request = client(account).list_tags_for_resources().resource_type(TagResourceType::Hostedzone).set_resource_ids(Some(ids));
    let answer = present(request.send().await.map_err(read_error("read the tags of hosted zones")))?;
    let tagged = |set: ResourceTagSet| set.resource_id.zip(set.tags);
    Ok(answer.map(|answer| answer.resource_tag_sets.into_iter().filter_map(tagged).collect()))
}

async fn submit(client: &Client, zone: &str, changes: Vec<Change>) -> Result<Option<Operation>, ProviderError> {
    let batch = ChangeBatch::builder().set_changes(Some(changes)).build().map_err(ProviderError::sdk(PROVIDER, "build a Route 53 DNS change"))?;
    let answer = client.change_resource_record_sets().hosted_zone_id(zone).change_batch(batch).send().await.map_err(write_error("change Route 53 record sets"))?;
    Ok(Some(answer.change_info().map(submitted).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?))
}

fn rows<'read>(account: &'read Account, zone: &'read str, name: Option<&'read Name>) -> impl Stream<Item = Result<ResourceRecordSet, ProviderError>> {
    let client = client(account);
    let serves = move |row: &str| name.is_none_or(|name| is_name(name, row));
    let rows = pages(PROVIDER, (name.map(|name| PresentationFormat::OCTAL.name(name)), None, None), move |(start, kind, identifier)| {
        let request = client.list_resource_record_sets().hosted_zone_id(zone).set_start_record_name(start).set_start_record_type(kind).set_start_record_identifier(identifier);
        async move {
            let page = request.send().await.map_err(read_error("list Route 53 record sets"))?;
            let next = page.next_record_name.filter(|next| serves(next)).map(|next| (Some(next), page.next_record_type, page.next_record_identifier));
            Ok((page.resource_record_sets, Ok(next)))
        }
    });
    rows.try_filter(move |row| ready(serves(row.name())))
}

async fn apex_sets(account: &Account, zone: &Observation<Zone>) -> Result<Vec<(RecordType, u32, ResourceRecordSet)>, DnsError> {
    let apex = zone.observed.apex()?;
    let sets = rows(account, &zone.identity.id, Some(&apex)).try_collect::<Vec<_>>().await?;
    let lasting = |set: ResourceRecordSet| {
        let kind = match set.r#type() {
            RrType::Ns => RecordType::NS,
            RrType::Soa => RecordType::SOA,
            _ => return None,
        };
        Some((kind, u32::try_from(set.ttl()?).ok()?, set))
    };
    Ok(sets.into_iter().filter_map(lasting).collect())
}

fn routing(set: &ResourceRecordSet) -> Option<Routing> {
    let policies = [
        (set.traffic_policy_instance_id().is_some(), Routing::TrafficPolicy),
        (set.weight().is_some(), Routing::Weighted),
        (set.region().is_some(), Routing::Latency),
        (set.failover().is_some(), Routing::Failover),
        (set.geo_location().is_some(), Routing::Geolocation),
        (set.geo_proximity_location().is_some(), Routing::Geoproximity),
        (set.cidr_routing_config().is_some(), Routing::IpBased),
        (set.multi_value_answer() == Some(true), Routing::MultivalueAnswer),
        (set.health_check_id().is_some(), Routing::HealthCheck),
        (set.set_identifier().is_some(), Routing::Other),
    ];
    policies.into_iter().find_map(|(is_stated, policy)| is_stated.then_some(policy))
}
