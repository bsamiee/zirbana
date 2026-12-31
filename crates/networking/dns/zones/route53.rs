use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_route53::config::retry::{RetryConfig, RetryMode};
use aws_sdk_route53::operation::get_hosted_zone::GetHostedZoneOutput;
use aws_sdk_route53::types::{
    Change, ChangeAction, ChangeBatch, DelegationSet, DnssecStatus, HostedZone, HostedZoneLimit, HostedZoneLimitType, LinkedService, ResourceRecord, ResourceRecordSet, ResourceTagSet, RrType, Tag,
    TagResourceType,
};
use aws_sdk_route53::{Client, config::Builder};
use aws_smithy_json::codec::JsonCodec;
use aws_smithy_schema::{codec::Codec, serde::ShapeSerializer};
use futures::future::{BoxFuture, OptionFuture, join_all, join3};
use futures::stream::{self, TryChunksError};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt};
use hickory_resolver::proto::rr::Name;
use itertools::Itertools;
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, read_error, submitted, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::http::{pages, parse};
use zirbana_accounts::{Condition, Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Scope, Submission, Supplier, present};

use super::{Content, Record, Visibility, Zone, ZoneProvider, check_unused, create_once, is_authority, list_record_sets, own_zone, policies};
use crate::capabilities::{Capabilities, Capacity, RequestLimits};
use crate::changes::Write;
use crate::errors::DnsError;
use crate::records::{RecordKey, RecordSet, presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const CAPABILITIES: Capabilities = Capabilities { values: Some(400), value_characters: Some(4_000), transaction: Some(RequestLimits { values: 1_000, characters: 32_000, .. }), .. };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { CAPABILITIES }

    fn list(&self) -> Discovery<'_, Zone> { read_each(self, items(client(self).list_hosted_zones().into_paginator().items().send())) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(read_zones(self, vec![identifier(id).to_owned()]).await?.pop()),
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Zone>::list(self)).await,
        }
    }

    async fn find_order(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { own_zone(self, domain, owner).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        create_once(self, domain, owner, async |apex| {
            let request = writer(self).create_hosted_zone().name(PresentationFormat::OCTAL.name(&apex)).caller_reference(Owner::name("zone", owner));
            let answer = request.send().await.map_err(write_error)?;
            let zone = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
            Ok(Submission::new(identifier(zone.id()), answer.change_info().map_or_default(submitted)))
        })
        .await
    }

    async fn mark(&self, zone: &Observation<Zone>, owner: Uuid) -> Result<Operation, ProviderError> {
        let request = writer(self).change_tags_for_resource().resource_type(TagResourceType::Hostedzone).resource_id(&zone.identity.id);
        request.add_tags(Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).send().await.map(|_| Operation::default()).map_err(write_error)
    }

    async fn delete(&self, zone: &Observation<Zone>, _: Uuid) -> Result<Operation, ProviderError> {
        check_unused(self, zone).await?;
        let answer = writer(self).delete_hosted_zone().id(&zone.identity.id).send().await.map_err(write_error)?;
        Ok(answer.change_info().map_or_default(submitted))
    }
}

fn read_each<'zones>(account: &'zones Account, zones: impl Stream<Item = Result<HostedZone, ProviderError>> + Send + 'zones) -> Discovery<'zones, Zone> {
    let batches = zones.map_ok(|zone| identifier(zone.id()).to_owned()).try_chunks(10).map_err(|TryChunksError(_, error)| error);
    batches.and_then(move |ids| read_zones(account, ids)).map_ok(|zones| stream::iter(zones).map(Ok)).try_flatten().boxed()
}

async fn read_zones(account: &Account, ids: Vec<String>) -> Result<Vec<Observation<Zone>>, ProviderError> {
    let client = client(account);
    let tagged = tag_sets(&client, ids.clone()).await?;
    let zones = ids.iter().map(async |id| {
        let answer = present(client.get_hosted_zone().id(id).send().await.map_err(read_error))?;
        answer.map(|answer| observed(id, &answer, &tagged)).transpose()
    });
    join_all(zones).await.into_iter().filter_map(Result::transpose).collect()
}

fn tag_sets(client: &Client, ids: Vec<String>) -> BoxFuture<'_, Result<Vec<ResourceTagSet>, ProviderError>> {
    let request = client.list_tags_for_resources().resource_type(TagResourceType::Hostedzone).set_resource_ids(Some(ids.clone()));
    let read = async move {
        match present(request.send().await.map_err(read_error))? {
            Some(answer) => Ok(answer.resource_tag_sets),
            None if ids.len() == 1 => Ok(Vec::new()),
            None => join_all(ids.into_iter().map(|id| tag_sets(client, vec![id]))).await.into_iter().flatten_ok().collect(),
        }
    };
    read.boxed()
}

fn observed(id: &str, answer: &GetHostedZoneOutput, tagged: &[ResourceTagSet]) -> Result<Observation<Zone>, ProviderError> {
    let zone = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
    let name = PresentationFormat::OCTAL.parse_name(zone.name(), &Name::root()).map_err(ProviderError::sdk(PROVIDER, "read the name of the hosted zone"))?;
    let service = zone.linked_service().and_then(LinkedService::service_principal).map(|service| Owner::Other(service.to_owned()));
    let marks = tagged.iter().filter(|set| set.resource_id() == Some(id)).flat_map(ResourceTagSet::tags).filter_map(|tag| tag.key().zip(tag.value()));
    let owner = service.or_else(|| Owner::among_or(marks, || Owner::named("zone", zone.caller_reference())));
    let servers = answer.delegation_set().into_iter().flat_map(DelegationSet::name_servers);
    let observed = Zone { visibility: visibility(zone), ..Zone::new(&PresentationFormat::ZONE.name(&name), Some(PROVIDER), servers) };
    Ok(Observation::new(id, id, owner, Condition::Ready, observed))
}

fn visibility(zone: &HostedZone) -> Option<Visibility> { zone.config().map(|config| if config.private_zone() { Visibility::Private } else { Visibility::Public }) }

fn is_name(name: &Name, text: &str) -> bool { PresentationFormat::OCTAL.parse_name(text, &Name::root()).is_ok_and(|read| read == *name) }

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Account {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        let client = client(self);
        let zones = pages(PROVIDER, (PresentationFormat::OCTAL.name(apex), None::<String>), move |(name, id)| {
            let request = client.list_hosted_zones_by_name().dns_name(name).set_hosted_zone_id(id);
            async move {
                let page = request.send().await.map_err(read_error)?;
                let next = page.next_dns_name.filter(|next| is_name(apex, next)).map(|next| (next, page.next_hosted_zone_id));
                Ok((page.hosted_zones, Ok(next)))
            }
        });
        read_each(self, zones.try_filter(move |zone| ready(is_name(apex, zone.name()) && visibility(zone) != Some(Visibility::Private))))
    }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError> {
        let (client, id, apex) = (client(self), &zone.identity.id, zone.observed.apex()?);
        let limit = client.get_hosted_zone_limit().hosted_zone_id(id).r#type(HostedZoneLimitType::MaxRrsetsByZone).send().map_err(read_error);
        let is_public = zone.observed.visibility != Some(Visibility::Private);
        let signing = is_public.then(|| client.get_dnssec().hosted_zone_id(id).send().map_err(read_error));
        let protections = items(client.list_resource_record_set_protections().hosted_zone_id(id).into_paginator().items().send()).try_collect::<Vec<_>>();
        let (limit, signing, protections) = join3(limit, OptionFuture::from(signing), protections).await;
        let (limit, signing) = (limit?, signing.transpose()?);
        let protected = protections?.into_iter().map(|entry| RecordKey::from_provider(&apex, entry.record_name(), entry.record_type().as_str(), PresentationFormat::OCTAL));
        let size = |count: i64| usize::try_from(count).ok();
        Ok(Capacity {
            capabilities: CAPABILITIES,
            limit: limit.limit().map(HostedZoneLimit::value).and_then(size),
            used: size(limit.count()),
            protected: protected.collect::<Result<_, _>>()?,
            is_signed: signing.as_ref().and_then(|answer| answer.status()).and_then(DnssecStatus::serve_signature).is_some_and(|status| status != "NOT_SIGNING"),
        })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (zone.identity.id.as_str(), zone.observed.apex()?);
        let names = keys.map(|keys| keys.iter().map(|key| &key.name).collect());
        let rows = list_record_sets(self.limits(), names, 300, rows(self, id, None), async |name| rows(self, id, Some(name)).try_collect::<Vec<_>>().await).await?;
        let observe = |row: ResourceRecordSet| {
            let key = RecordKey::from_provider(&apex, row.name(), row.r#type().as_str(), PresentationFormat::OCTAL)?;
            let ttl = row.ttl().and_then(|ttl| ttl.try_into().ok());
            let texts = row.resource_records().iter().map(ResourceRecord::value);
            let native = described(&row)?;
            let policies = policies(&native, &["AliasTarget", "Name", "ResourceRecords", "SetIdentifier", "TTL", "Type"]);
            let content = match row.alias_target() {
                _ if row.set_identifier().is_some() || !policies.is_empty() => Content::Routed { policies },
                Some(target) => Content::Alias { target: target.dns_name().to_owned() },
                None => RecordSet::from_provider(&key, ttl, texts.map(|text| PresentationFormat::OCTAL.parse(&key, text))).into(),
            };
            Ok(Record::observe(row.set_identifier().map(|variant| format!("{key} {variant}")), row.r#type().as_str(), Record { key, ttl, content, native }))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn send(&self, zone: &Observation<Zone>, writes: &[Write<'_>], _: Option<Uuid>) -> Result<Operation, DnsError> {
        let apex = zone.observed.apex()?;
        let changes = writes.iter().flat_map(|Write { key, current, desired }| {
            let is_lasting = is_authority(&apex, key);
            let deletion = current.filter(|_| !is_lasting).map(|row| change(ChangeAction::Delete, key, row.observed.ttl, texts(row)?));
            let action = if is_lasting { ChangeAction::Upsert } else { ChangeAction::Create };
            let addition = desired.as_ref().map(|set| change(action, key, set.ttl().seconds(), set.values().iter().map(|value| PresentationFormat::OCTAL.write(value)).collect()));
            deletion.into_iter().chain(addition)
        });
        Ok(submit(self, &zone.identity.id, changes.collect::<Result<_, _>>()?).await?)
    }

    async fn set_ttl(&self, zone: &Observation<Zone>, row: &Observation<Record>, ttl: u32) -> Result<Operation, ProviderError> {
        submit(self, &zone.identity.id, vec![change(ChangeAction::Upsert, &row.observed.key, Some(ttl), texts(row)?)?]).await
    }
}

fn rows<'read>(account: &'read Account, zone: &'read str, name: Option<&'read Name>) -> impl Stream<Item = Result<ResourceRecordSet, ProviderError>> {
    let client = client(account);
    let serves = move |row: &str| name.is_none_or(|name| is_name(name, row));
    let rows = pages(PROVIDER, (name.map(|name| PresentationFormat::OCTAL.name(name)), None, None), move |(start, kind, identifier)| {
        let request = client.list_resource_record_sets().hosted_zone_id(zone).set_start_record_name(start).set_start_record_type(kind).set_start_record_identifier(identifier);
        async move {
            let page = request.send().await.map_err(read_error)?;
            let next = page.next_record_name.filter(|next| serves(next)).map(|next| (Some(next), page.next_record_type, page.next_record_identifier));
            Ok((page.resource_record_sets, Ok(next)))
        }
    });
    rows.try_filter(move |row| ready(serves(row.name())))
}

fn described(set: &ResourceRecordSet) -> Result<Value, ProviderError> {
    let mut json = JsonCodec::default().create_serializer();
    json.write_struct(ResourceRecordSet::SCHEMA, set).map_err(ProviderError::sdk(PROVIDER, "describe a record set"))?;
    parse(&json.finish()).map_err(ProviderError::sdk(PROVIDER, "describe a record set"))
}

// --- [REQUESTS]

fn client(account: &Account) -> Client { Client::from_conf(paced(account).build()) }

fn writer(account: &Account) -> Client { Client::from_conf(paced(account).retry_classifier(SafeMutationRetries).build()) }

fn paced(account: &Account) -> Builder {
    let retries = account.config().retry_config().cloned().unwrap_or_else(RetryConfig::standard);
    Builder::from(account.config()).retry_config(retries.with_retry_mode(RetryMode::Adaptive))
}

fn texts(row: &Observation<Record>) -> Result<Vec<String>, ProviderError> {
    let records = PROVIDER.decode::<Vec<BTreeMap<String, String>>>(row.observed.native.get("ResourceRecords").unwrap_or(&Value::Null))?;
    Ok(records.into_iter().flat_map(BTreeMap::into_values).collect())
}

fn change(action: ChangeAction, key: &RecordKey, ttl: Option<u32>, texts: Vec<String>) -> Result<Change, ProviderError> {
    let records = texts.into_iter().map(|text| ResourceRecord::builder().value(text).build()).collect::<Result<Vec<_>, _>>();
    let set = ResourceRecordSet::builder().name(PresentationFormat::OCTAL.name(&key.name)).r#type(RrType::from(<&str>::from(key.kind))).set_ttl(ttl.map(i64::from));
    let set = records.and_then(|records| set.set_resource_records(Some(records)).build());
    set.and_then(|set| Change::builder().action(action).resource_record_set(set).build()).map_err(ProviderError::sdk(PROVIDER, "build a Route 53 DNS change"))
}

async fn submit(account: &Account, zone: &str, changes: Vec<Change>) -> Result<Operation, ProviderError> {
    let batch = ChangeBatch::builder().set_changes(Some(changes)).build().map_err(ProviderError::sdk(PROVIDER, "build a Route 53 DNS change"))?;
    let answer = writer(account).change_resource_record_sets().hosted_zone_id(zone).change_batch(batch).send().await.map_err(write_error)?;
    answer.change_info().map(submitted).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())
}
