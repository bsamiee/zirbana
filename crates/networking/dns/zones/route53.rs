use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_route53::config::retry::{RetryConfig, RetryMode};
use aws_sdk_route53::error::BuildError;
use aws_sdk_route53::types::{
    AzAffinityLocationType, Change, ChangeAction, ChangeBatch, DelegationSet, HostedZone, LinkedService, ResourceRecord, ResourceRecordSet, ResourceRecordSetFailover, ResourceRecordSetRegion,
    ResourceTagSet, RrType, Tag, TagResourceType,
};
use aws_sdk_route53::{Client, config::Builder};
use futures::{Stream, StreamExt, TryStreamExt, future::join, stream, stream::TryChunksError};
use hickory_resolver::proto::rr::Name;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, read_error, submitted, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Submission, Supplier, aws_sdk::SafeMutationRetries, http::pages, present};

use super::record_requests::{list_record_sets, record_names, record_set_batches, submit_changes};
use super::{Visibility, Zone, ZoneProvider, create_once, find_owned_zone, unused};
use crate::changes::{Capabilities, Record, RecordChange};
use crate::records::{RecordKey, RecordSet};
use crate::{errors::DnsError, records::presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Account {
    fn list(&self) -> Discovery<'_, Zone> {
        let zones = items(client(self).list_hosted_zones().into_paginator().items().send(), "list Route 53 hosted zones");
        let batches = zones.try_chunks(10).map_err(|TryChunksError(_, error)| error);
        let observed = batches.and_then(async |batch: Vec<HostedZone>| match marks(self, batch.iter().map(|zone| identifier(zone.id()).to_owned()).collect()).await? {
            Some(marks) => batch.iter().map(|zone| observed(zone, &marks, None)).collect(),
            None => found(self, batch).try_collect().await,
        });
        observed.map_ok(|found: Vec<_>| stream::iter(found.into_iter().map(Ok))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let id = match lookup {
            Lookup::Id(id) => identifier(id).to_owned(),
            Lookup::Owner(_) => match lookup.select(PROVIDER, Supplier::<Zone>::list(self)).await? {
                Some(found) => found.identity.id,
                None => return Ok(None),
            },
        };
        let held = async { present(client(self).get_hosted_zone().id(&id).send().await.map_err(read_error("read the Route 53 hosted zone"))) };
        let (held, marks) = join(held, marks(self, vec![id.clone()])).await;
        let Some((answer, marks)) = held?.zip(marks?) else { return Ok(None) };
        let zone = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("hosted zone {id}")))?;
        observed(zone, &marks, answer.delegation_set()).map(Some)
    }

    async fn recover(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { find_owned_zone(self, domain, owner).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        create_once(self, domain, owner, async |apex| {
            let request = writer(self).create_hosted_zone().name(PresentationFormat::OCTAL.name(&apex)).caller_reference(Owner::name("zone", owner));
            let answer = request.send().await.map_err(write_error("create a public Route 53 hosted zone"))?;
            let made = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
            Ok(Submission::new(identifier(made.id()), answer.change_info().map(submitted)))
        })
        .await
    }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = writer(self).change_tags_for_resource().resource_type(TagResourceType::Hostedzone).resource_id(&found.identity.id);
        request.add_tags(Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).send().await.map(|_| None).map_err(write_error("mark the owner of the hosted zone"))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, found).await?;
        let answer = present(writer(self).delete_hosted_zone().id(&found.identity.id).send().await.map_err(write_error("delete the Route 53 hosted zone")))?;
        Ok(answer.and_then(|answer| answer.change_info).as_ref().map(submitted))
    }
}

#[async_trait]
impl ZoneProvider for Account {
    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        let named = async move {
            let client = client(self);
            let zones = pages(PROVIDER, (PresentationFormat::OCTAL.name(apex), None::<String>), async |(name, id)| {
                let page = client.list_hosted_zones_by_name().dns_name(name).set_hosted_zone_id(id).send().await.map_err(read_error("find a Route 53 hosted zone"))?;
                let next = page.next_dns_name.filter(|next| is_name(apex, next)).map(|next| (next, page.next_hosted_zone_id));
                Ok((page.hosted_zones, Ok(next)))
            });
            zones.try_filter(|zone| ready(is_name(apex, zone.name()) && visibility(zone) != Some(Visibility::Private))).try_collect().await
        };
        stream::once(named).map_ok(|zones| found(self, zones)).try_flatten().boxed()
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (zone.identity.id.as_str(), zone.observed.apex()?);
        let rows = list_record_sets(keys.map(record_names), 300, rows(self, id, None), async |name| rows(self, id, Some(name)).try_collect::<Vec<_>>().await).await?;
        let observe = |row: ResourceRecordSet| {
            let key = RecordKey::from_provider(&apex, row.name(), row.r#type().as_str(), PresentationFormat::OCTAL)?;
            let is_simple = row.set_identifier().is_none()
                && row.alias_target().is_none()
                && row.traffic_policy_instance_id().is_none()
                && row.health_check_id().is_none()
                && !row.multi_value_answer().unwrap_or_default();
            let texts = row.resource_records().iter().map(ResourceRecord::value);
            let value = is_simple.then(|| RecordSet::from_provider(&key, row.ttl(), texts.clone().map(|text| PresentationFormat::OCTAL.parse(&key, text))));
            let native = match &value {
                Some(_) => texts.collect(),
                None => json!({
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
            Ok(Record::observe(key.clone(), row.set_identifier().map(|variant| format!("{key} {variant}")), value, native))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let native = |action: ChangeAction, (key, ttl, texts): (&RecordKey, u32, Vec<String>)| {
            let records = texts.into_iter().map(|text| ResourceRecord::builder().value(text).build()).collect::<Result<Vec<_>, _>>()?;
            let row = ResourceRecordSet::builder().name(PresentationFormat::OCTAL.name(&key.name)).r#type(RrType::from(<&str>::from(key.kind))).ttl(ttl.into()).set_resource_records(Some(records));
            Change::builder().action(action).resource_record_set(row.build()?).build()
        };
        let client = writer(self);
        let requests = record_set_batches(changes, held, PresentationFormat::OCTAL)?.map(async |(deleted, created)| {
            let rows = deleted.into_iter().map(|set| native(ChangeAction::Delete, set)).chain(created.into_iter().map(|set| native(ChangeAction::Create, set)));
            let batch = rows.collect::<Result<Vec<_>, BuildError>>().and_then(|rows| ChangeBatch::builder().set_changes(Some(rows)).build());
            let request = client.change_resource_record_sets().hosted_zone_id(&zone.identity.id).change_batch(batch.map_err(ProviderError::sdk(PROVIDER, "build a Route 53 DNS change"))?);
            let answer = request.send().await.map_err(write_error("change Route 53 record sets"))?;
            Ok(Some(answer.change_info().map(submitted).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?))
        });
        submit_changes([requests]).await
    }
}

fn found(account: &Account, zones: Vec<HostedZone>) -> impl Stream<Item = Result<Observation<Zone>, ProviderError>> {
    stream::iter(zones.into_iter().map(Ok)).try_filter_map(async |zone: HostedZone| Supplier::<Zone>::find(account, Lookup::Id(zone.id())).await)
}

fn observed(held: &HostedZone, marks: &BTreeMap<String, Owner>, delegation: Option<&DelegationSet>) -> Result<Observation<Zone>, ProviderError> {
    let id = identifier(held.id());
    let name = PresentationFormat::OCTAL.parse_name(held.name(), &Name::root()).map_err(ProviderError::sdk(PROVIDER, "read the name of the hosted zone"))?;
    let service = held.linked_service().and_then(LinkedService::service_principal).map(|service| Owner::Other(service.to_owned()));
    let owner = service.or_else(|| marks.get(id).cloned()).or_else(|| Owner::named("zone", held.caller_reference()));
    let zone = Zone { visibility: visibility(held), ..Zone::new(&PresentationFormat::ZONE.name(&name), Some(PROVIDER), delegation.into_iter().flat_map(DelegationSet::name_servers)) };
    Ok(Observation::new(id, id, owner, true, zone))
}

fn visibility(held: &HostedZone) -> Option<Visibility> { held.config().map(|config| if config.private_zone() { Visibility::Private } else { Visibility::Public }) }

fn is_name(name: &Name, text: &str) -> bool { PresentationFormat::OCTAL.parse_name(text, &Name::root()).is_ok_and(|read| read == *name) }

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

// --- [REQUESTS]

fn client(account: &Account) -> Client { Client::from_conf(paced(account).build()) }

fn writer(account: &Account) -> Client { Client::from_conf(paced(account).retry_classifier(SafeMutationRetries).build()) }

fn paced(account: &Account) -> Builder {
    let retries = account.config().retry_config().cloned().unwrap_or_else(RetryConfig::standard);
    Builder::from(account.config()).retry_config(retries.with_retry_mode(RetryMode::Adaptive))
}

async fn marks(account: &Account, ids: Vec<String>) -> Result<Option<BTreeMap<String, Owner>>, ProviderError> {
    let request = client(account).list_tags_for_resources().resource_type(TagResourceType::Hostedzone).set_resource_ids(Some(ids));
    let answer = present(request.send().await.map_err(read_error("read the tags of hosted zones")))?;
    let marked = |set: ResourceTagSet| {
        let mark = Owner::among(set.tags().iter().filter_map(|tag| tag.key().zip(tag.value())));
        set.resource_id.zip(mark)
    };
    Ok(answer.map(|answer| answer.resource_tag_sets.into_iter().filter_map(marked).collect()))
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
