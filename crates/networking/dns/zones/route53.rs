use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_route53::Client;
use aws_sdk_route53::config::Builder;
use aws_sdk_route53::config::retry::{RetryConfig, RetryMode};
use aws_sdk_route53::error::BuildError;
use aws_sdk_route53::operation::list_resource_record_sets::ListResourceRecordSetsOutput;
use aws_sdk_route53::types::{
    Change, ChangeAction, ChangeBatch, ChangeInfo, ChangeStatus, DelegationSet, HostedZone, LinkedService, ResourceRecord, ResourceRecordSet, ResourceTagSet, RrType, Tag, TagResourceType,
};
use futures::future::{OptionFuture, join};
use futures::stream::TryChunksError;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::Name;
use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, read_error, write_error};
use zirbana_accounts::aws_sdk::ThrottledAlone;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Submission, Supplier, present};

use super::{Visibility, Zone, ZoneProvider, made, unused};
use crate::changes::{Capabilities, Record, RecordChange, at_names, batched, sequence};
use crate::errors::DnsError;
use crate::records::native::{NativeSet, native_sets, parse_native};
use crate::records::presentation::TextForm;
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const REFERENCE: &str = "zone";

const BATCH_RECORDS: usize = 1_000;
const BATCH_CHARACTERS: usize = 32_000;
const TAGGED_ZONES: usize = 10;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Account {
    fn list(&self) -> Discovery<'_, Zone> {
        let zones = items(client(self).list_hosted_zones().into_paginator().items().send(), "list Route 53 hosted zones");
        let batches = zones.try_chunks(TAGGED_ZONES).map_err(|TryChunksError(_, error)| error);
        let observed = batches.and_then(async |batch: Vec<HostedZone>| {
            let marks = marks(self, batch.iter().map(|zone| identifier(zone.id()).to_owned()).collect()).await?;
            match marks {
                Some(marks) => batch.iter().map(|zone| observed(zone, &marks, None)).collect(),
                None => {
                    let remaining = stream::iter(batch.into_iter().map(Ok)).try_filter_map(async |zone: HostedZone| Supplier::<Zone>::find(self, Lookup::Id(zone.id())).await);
                    remaining.try_collect().await
                }
            }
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
        let missing = || ProviderError::incomplete(PROVIDER, format_args!("hosted zone {id}"));
        let observed = held?.zip(marks?).map(|(answer, marks)| answer.hosted_zone().ok_or_else(missing).and_then(|zone| observed(zone, &marks, answer.delegation_set())));
        observed.transpose()
    }

    async fn recover(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { Lookup::Owner(owner).select(PROVIDER, self.serving(domain)).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(made) = made(self, domain, owner).await? {
            return Ok(made);
        }
        let request = writer(self).create_hosted_zone().name(TextForm::Octal.name(&apex(domain)?)).caller_reference(Owner::name(REFERENCE, owner));
        let answer = request.send().await.map_err(write_error("create a public Route 53 hosted zone"))?;
        let made = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
        Ok(Submission::new(identifier(made.id()), answer.change_info().map(submitted)))
    }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = writer(self).change_tags_for_resource().resource_type(TagResourceType::Hostedzone).resource_id(&found.identity.id);
        request.add_tags(Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).send().await.map_err(write_error("mark the owner of the hosted zone"))?;
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, found).await?;
        let answer = present(writer(self).delete_hosted_zone().id(&found.identity.id).send().await.map_err(write_error("delete the Route 53 hosted zone")))?;
        Ok(answer.and_then(|answer| answer.change_info).as_ref().map(submitted))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<String>(PROVIDER)?;
        let answer = present(client(self).get_change().id(&id).send().await.map_err(read_error("read the Route 53 change")))?;
        match answer.map(|answer| answer.change_info.map(|change| change.status)) {
            None => Ok(Progress::Expired),
            Some(Some(ChangeStatus::Insync)) => Ok(Progress::Finished),
            Some(Some(ChangeStatus::Pending)) => Ok(Progress::Pending { after: None }),
            Some(status) => Err(ProviderError::sdk(PROVIDER, "read the Route 53 change")(format!("{id} reported {status:?}"))),
        }
    }
}

#[async_trait]
impl ZoneProvider for Account {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> {
        let named = async move {
            let (client, apex) = (client(self), apex(domain)?);
            let serves = |name: &str| TextForm::Octal.parse_name(name).is_ok_and(|name| name == apex);
            let zones = pages(PROVIDER, (TextForm::Octal.name(&apex), None::<String>), async |(name, id)| {
                let page = client.list_hosted_zones_by_name().dns_name(name).set_hosted_zone_id(id).send().await.map_err(read_error("find a Route 53 hosted zone"))?;
                let next = page.next_dns_name.filter(|next| serves(next)).map(|next| (next, page.next_hosted_zone_id));
                Ok((stream::iter(page.hosted_zones.into_iter().map(Ok)), Ok(next)))
            });
            let public = zones.try_flatten().try_filter(|zone| ready(serves(zone.name()) && visibility(zone) != Some(Visibility::Private)));
            public.try_collect::<Vec<_>>().await
        };
        let zones = stream::once(named).map_ok(|zones| stream::iter(zones.into_iter().map(Ok))).try_flatten();
        zones.try_filter_map(async |zone: HostedZone| Supplier::<Zone>::find(self, Lookup::Id(zone.id())).await).boxed()
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (zone.identity.id.as_str(), zone.observed.apex()?);
        let holds_names = keys.is_some_and(|keys| !keys.iter().map(|key| &key.name).all_equal());
        let first = OptionFuture::from(holds_names.then(|| page(self, id, (None, None, None)))).await.transpose()?;
        let rows = match first {
            Some(whole) if !whole.is_truncated => whole.resource_record_sets,
            _ => at_names(keys, async |name| rows(self, id, name).await).await?,
        };
        let observe = |row: ResourceRecordSet| {
            let key = RecordKey::within(&apex, row.name(), row.r#type().as_str(), TextForm::Octal)?;
            let is_simple = row.set_identifier().is_none() && row.alias_target().is_none() && row.traffic_policy_instance_id().is_none() && row.health_check_id().is_none();
            let data = row.resource_records().iter().map(ResourceRecord::value).collect::<Vec<_>>();
            let value = is_simple.then(|| parse_native(PROVIDER, &key, row.ttl(), data.iter().copied(), TextForm::Octal));
            Ok(Record::observe(key.clone(), row.set_identifier().map(|variant| format!("{key} {variant}")), value, json!(data)))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (deleted, created) = native_sets(changes, held, TextForm::Octal)?;
        let native = |action: ChangeAction, NativeSet { key, ttl, data }: NativeSet| {
            let records = data.iter().map(|value| ResourceRecord::builder().value(value).build()).collect::<Result<Vec<_>, _>>()?;
            let set = ResourceRecordSet::builder().name(TextForm::Octal.name(&key.name)).r#type(RrType::from(<&str>::from(key.kind))).ttl(ttl.into()).set_resource_records(Some(records)).build()?;
            Change::builder().action(action).resource_record_set(set).build().map(|change| (key.name, change))
        };
        let refused = |source: BuildError| ProviderError::sdk(PROVIDER, "build a Route 53 DNS change")(source);
        let rows = deleted.into_iter().map(|set| native(ChangeAction::Delete, set)).chain(created.into_iter().map(|set| native(ChangeAction::Create, set)));
        let rows = rows.collect::<Result<Vec<_>, _>>().map_err(refused)?;
        let fits = |batch: &[Change], group: &[Change]| {
            let records = || batch.iter().chain(group).filter_map(Change::resource_record_set).flat_map(ResourceRecordSet::resource_records);
            records().count() <= BATCH_RECORDS && records().map(|record| record.value().chars().count()).sum::<usize>() <= BATCH_CHARACTERS
        };
        let client = writer(self);
        sequence(
            batched(rows, fits)?
                .map(async |batch| {
                    let batch = ChangeBatch::builder().set_changes(Some(batch)).build().map_err(refused)?;
                    let request = client.change_resource_record_sets().hosted_zone_id(&zone.identity.id).change_batch(batch);
                    let answer = request.send().await.map_err(write_error("change Route 53 record sets"))?;
                    let change = answer.change_info().ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?;
                    Ok(Some(submitted(change)))
                })
                .collect(),
        )
        .await
    }
}

fn apex(domain: &str) -> Result<Name, ProviderError> { absolute(domain).map_err(|error| error.at(PROVIDER)) }

fn observed(held: &HostedZone, marks: &BTreeMap<String, Owner>, delegation: Option<&DelegationSet>) -> Result<Observation<Zone>, ProviderError> {
    let id = identifier(held.id());
    let domain = TextForm::Zone.name(&TextForm::Octal.parse_name(held.name()).map_err(|error| error.at(PROVIDER))?);
    let service = held.linked_service().and_then(LinkedService::service_principal).map(|service| Owner::Other(service.to_owned()));
    let owner = service.or_else(|| marks.get(id).cloned()).or_else(|| Owner::named(REFERENCE, held.caller_reference()));
    let zone = Zone { visibility: visibility(held), ..Zone::new(&domain, Some(PROVIDER), delegation.into_iter().flat_map(DelegationSet::name_servers)) };
    Ok(Observation::new(id, id, owner, true, zone))
}

fn visibility(held: &HostedZone) -> Option<Visibility> { held.config().map(|config| if config.private_zone() { Visibility::Private } else { Visibility::Public }) }

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

fn submitted(change: &ChangeInfo) -> Operation { Operation::new(PROVIDER, change.id().into()) }

// --- [REQUESTS]

fn client(account: &Account) -> Client { Client::from_conf(paced(account).build()) }

fn writer(account: &Account) -> Client { Client::from_conf(paced(account).retry_classifier(ThrottledAlone).build()) }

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

async fn rows(account: &Account, zone: &str, name: Option<&Name>) -> Result<Vec<ResourceRecordSet>, ProviderError> {
    let serves = |row: &str| name.is_none_or(|name| TextForm::Octal.parse_name(row).is_ok_and(|found| found == *name));
    let rows = pages(PROVIDER, (name.map(|name| TextForm::Octal.name(name)), None, None), async |start| {
        let page = page(account, zone, start).await?;
        let next = page.next_record_name.filter(|next| serves(next)).map(|next| (Some(next), page.next_record_type, page.next_record_identifier));
        Ok((stream::iter(page.resource_record_sets.into_iter().map(Ok)), Ok(next)))
    });
    rows.try_flatten().try_filter(|row| ready(serves(row.name()))).try_collect().await
}

async fn page(account: &Account, zone: &str, (name, kind, identifier): (Option<String>, Option<RrType>, Option<String>)) -> Result<ListResourceRecordSetsOutput, ProviderError> {
    let request = client(account).list_resource_record_sets().hosted_zone_id(zone).set_start_record_name(name).set_start_record_type(kind).set_start_record_identifier(identifier);
    request.send().await.map_err(read_error("list Route 53 record sets"))
}
