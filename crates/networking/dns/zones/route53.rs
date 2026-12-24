use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_route53::Client;
use aws_sdk_route53::config::retry::RetryConfig;
use aws_sdk_route53::error::{BuildError, ProvideErrorMetadata};
use aws_sdk_route53::operation::delete_hosted_zone::DeleteHostedZoneError;
use aws_sdk_route53::operation::get_hosted_zone::GetHostedZoneError;
use aws_sdk_route53::types::{
    Change, ChangeAction, ChangeBatch, ChangeInfo, ChangeStatus, DelegationSet, HostedZone, HostedZoneConfig, ResourceRecord, ResourceRecordSet, ResourceTagSet, RrType, Tag, TagResourceType,
};
use backon::{ExponentialBuilder, Retryable};
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RecordType};
use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::http::pages;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, named};
use crate::changes::{Capabilities, Record, RecordChange, Row, batched, observations, sequence};
use crate::errors::DnsError;
use crate::records::native::{NativeSet, native_sets, parse_native};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const BATCH_RECORDS: usize = 1_000;
const BATCH_CHARACTERS: usize = 32_000;
const TAGGED_ZONES: usize = 10;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    account: Account,
    client: Client,
    once: Client,
}

impl Zones {
    #[must_use]
    pub fn new(account: Account) -> Self {
        let client = Client::new(account.config());
        let once = Client::new(&account.config().to_builder().retry_config(RetryConfig::disabled()).build());
        Self { account, client, once }
    }
}

#[async_trait]
impl Scope for Zones {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.account.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.account.account().await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<String>(PROVIDER)?;
        let answer = match self.client.get_change().id(&id).send().await {
            Err(source) if source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchChange") => return Ok(Progress::Expired),
            answer => answer.map_err(read_error("read the Route 53 change"))?,
        };
        match answer.change_info().map(ChangeInfo::status) {
            Some(ChangeStatus::Insync) => Ok(Progress::Finished),
            Some(ChangeStatus::Pending) => Ok(Progress::Pending { after: None }),
            status => Err(ProviderError::sdk(PROVIDER, "read the Route 53 change")(format!("{id} reported {status:?}"))),
        }
    }
}

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> {
        let zones = stream::once(async { self.client.list_hosted_zones().into_paginator().items().send().try_collect().await.map_err(read_error("list Route 53 hosted zones")) });
        let tagged = zones.map_ok(|zones| stream::iter(zones.into_iter().chunks(TAGGED_ZONES).into_iter().map(|zones| Ok(zones.collect_vec())).collect_vec())).try_flatten();
        let observed = tagged.and_then(async |batch: Vec<HostedZone>| {
            let owners = self.owners(batch.iter().map(|zone| identifier(zone.id()).to_owned())).await?;
            Ok(stream::iter(core::iter::zip(batch, owners).map(|(zone, owner)| Ok(observed(&zone, owner, None, visibility(&zone, None, false)))).collect_vec()))
        });
        observed.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let id = match lookup {
            Lookup::Id(id) => identifier(id).to_owned(),
            Lookup::Owner(_) => match lookup.select(PROVIDER, self.list()).await? {
                Some(found) => found.identity.id,
                None => return Ok(None),
            },
        };
        let answer = match self.client.get_hosted_zone().id(&id).send().await {
            Err(source) if source.as_service_error().is_some_and(GetHostedZoneError::is_no_such_hosted_zone) => return Ok(None),
            answer => answer.map_err(read_error("read the Route 53 hosted zone"))?,
        };
        let held = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("hosted zone {id}")))?;
        let owner = self.owners([id]).await?.into_iter().next().flatten();
        Ok(Some(observed(held, owner, answer.delegation_set(), visibility(held, answer.delegation_set(), !answer.vpcs().is_empty()))))
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let answer = self.client.create_hosted_zone().name(domain).caller_reference(owner.to_string()).send().await.map_err(write_error("create a public Route 53 hosted zone"))?;
        let made = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
        let submission = named(domain, PROVIDER, observed(made, None, answer.delegation_set(), Some(Visibility::Public)))?;
        Ok(Submission { operation: answer.change_info().map(submitted), ..submission })
    }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = self.once.change_tags_for_resource().resource_type(TagResourceType::Hostedzone).resource_id(&found.identity.id);
        request.add_tags(Tag::builder().key(Owner::KEY).value(owner.to_string()).build()).send().await.map_err(write_error("mark the owner of the hosted zone"))?;
        Ok(None)
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.once.delete_hosted_zone().id(&found.identity.id).send().await {
            Ok(answer) => Ok(answer.change_info().map(submitted)),
            Err(source) if source.as_service_error().is_some_and(DeleteHostedZoneError::is_no_such_hosted_zone) => Ok(None),
            Err(source) => Err(write_error("delete the Route 53 hosted zone")(source)),
        }
    }
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, ..Capabilities::default() } }

    async fn serving(&self, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
        let listed = self.client.list_hosted_zones_by_name().dns_name(domain).send().await.map_err(read_error("find a public Route 53 hosted zone"))?;
        let public = listed.hosted_zones().iter().filter(|zone| zone.name().trim_end_matches('.').eq_ignore_ascii_case(domain) && zone.config().is_none_or(|config| !config.private_zone()));
        match PROVIDER.unique(domain, public)? {
            Some(zone) => self.find(Lookup::Id(zone.id())).await,
            None => Ok(None),
        }
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let id = &zone.identity.id;
        let rows = match keys {
            Some(keys) => {
                let names = keys.iter().map(|key| &key.name).collect::<BTreeSet<_>>();
                join_all(names.into_iter().map(|name| self.rows(id, Some(name)))).await.into_iter().collect::<Result<Vec<_>, _>>()?
            }
            None => vec![self.rows(id, None).await?],
        };
        observations(
            rows.into_iter().flatten(),
            keys,
            |row| Ok(RecordKey { name: absolute(row.name())?, kind: row.r#type().as_str().parse().unwrap_or(RecordType::Unknown(0)) }),
            |row, key| {
                let is_simple = row.set_identifier().is_none() && row.alias_target().is_none() && row.traffic_policy_instance_id().is_none() && row.health_check_id().is_none();
                let data = row.resource_records().iter().map(ResourceRecord::value).collect::<Vec<_>>();
                let ttl = row.ttl().and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, key));
                let value = is_simple.then(|| parse_native(key, ttl?, data.iter().copied())).transpose()?.flatten();
                Ok(Row { id: row.set_identifier().map(|variant| format!("{key} {variant}")), revision: None, owner: None, value, native: json!(data) })
            },
        )
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (deleted, created) = native_sets(changes, held)?;
        let native = |action: ChangeAction, NativeSet { key, ttl, data }: NativeSet| {
            let records = data.iter().map(|value| ResourceRecord::builder().value(value).build()).collect::<Result<Vec<_>, _>>()?;
            let set = ResourceRecordSet::builder().name(key.name.to_ascii()).r#type(RrType::from(<&str>::from(key.kind))).ttl(ttl.into()).set_resource_records(Some(records)).build()?;
            Change::builder().action(action).resource_record_set(set).build().map(|change| (key.name, change))
        };
        let refused = |source: BuildError| ProviderError::sdk(PROVIDER, "build a Route 53 DNS change")(source);
        let rows = deleted.into_iter().map(|set| native(ChangeAction::Delete, set)).chain(created.into_iter().map(|set| native(ChangeAction::Create, set)));
        let rows = rows.collect::<Result<Vec<_>, _>>().map_err(refused)?;
        let fits = |batch: &[Change], group: &[Change]| {
            let records = || batch.iter().chain(group).filter_map(Change::resource_record_set).flat_map(ResourceRecordSet::resource_records);
            records().count() <= BATCH_RECORDS && records().map(|record| record.value().chars().count()).sum::<usize>() <= BATCH_CHARACTERS
        };
        sequence(
            batched(rows, fits)?
                .map(async |batch| {
                    let request = Uuid::new_v4().to_string();
                    let batch = ChangeBatch::builder().comment(&request).set_changes(Some(batch)).build().map_err(refused)?;
                    let call = self.once.change_resource_record_sets().hosted_zone_id(&zone.identity.id).change_batch(batch);
                    let answer = (async || call.clone().send().await)
                        .retry(ExponentialBuilder::default().with_jitter())
                        .when(|source| matches!(source.as_service_error().and_then(ProvideErrorMetadata::code), Some("PriorRequestNotComplete" | "Throttling" | "ThrottlingException")))
                        .await;
                    match answer.map_err(write_error("change Route 53 record sets")) {
                        Ok(answer) => answer.change_info().map(submitted).map(Some).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed().into()),
                        Err(error) if error.rejected() => Err(error.into()),
                        Err(error) => self.recovered(&zone.identity.id, &request).await.map(Some).ok_or_else(|| error.into()),
                    }
                })
                .collect(),
        )
        .await
    }
}

impl Zones {
    async fn owners(&self, ids: impl IntoIterator<Item = String>) -> Result<Vec<Option<Owner>>, ProviderError> {
        let ids = ids.into_iter().collect_vec();
        let request = self.client.list_tags_for_resources().resource_type(TagResourceType::Hostedzone).set_resource_ids(Some(ids.clone()));
        let answer = request.send().await.map_err(read_error("read the tags of hosted zones"))?;
        let marked = |id: &String| {
            let tags = answer.resource_tag_sets().iter().find(|set| set.resource_id() == Some(id)).map_or_default(ResourceTagSet::tags);
            Owner::among(tags.iter().filter_map(|tag| tag.key().zip(tag.value())))
        };
        Ok(ids.iter().map(marked).collect())
    }

    async fn rows(&self, zone: &str, name: Option<&Name>) -> Result<Vec<ResourceRecordSet>, ProviderError> {
        let serves = |row: &str| name.is_none_or(|name| absolute(row).is_ok_and(|found| found == *name));
        let rows = pages(PROVIDER, (name.map(Name::to_ascii), None::<String>, None::<String>), async |(start, start_kind, start_identifier)| {
            let request = self.client.list_resource_record_sets().hosted_zone_id(zone).set_start_record_name(start);
            let request = request.set_start_record_type(start_kind.as_deref().map(RrType::from)).set_start_record_identifier(start_identifier);
            let page = request.send().await.map_err(read_error("list Route 53 record sets"))?;
            let kind = page.next_record_type.map(|kind| kind.as_str().to_owned());
            let next = page.next_record_name.filter(|next| page.is_truncated && serves(next)).map(|next| (Some(next), kind, page.next_record_identifier));
            Ok((stream::iter(page.resource_record_sets.into_iter().map(Ok)), Ok(next)))
        });
        rows.try_flatten().try_filter(|row| core::future::ready(serves(row.name()))).try_collect().await
    }

    async fn recovered(&self, zone: &str, request: &str) -> Option<Operation> {
        let submitted = self.client.list_hosted_zone_change_batches().hosted_zone_id(zone).send().await.ok()?;
        let found = submitted.change_batch_summaries().iter().find(|batch| batch.comment() == Some(request))?;
        Some(Operation::new(PROVIDER, found.change_id().into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn observed(held: &HostedZone, mark: Option<Owner>, delegation: Option<&DelegationSet>, visibility: Option<Visibility>) -> Observation<Zone> {
    let id = identifier(held.id());
    let owner = mark.or_else(|| held.caller_reference().parse().ok().map(Owner::Request));
    let zone = Zone { visibility, ..Zone::new(held.name(), Some(PROVIDER), delegation.into_iter().flat_map(DelegationSet::name_servers)) };
    Observation::new(id, id, owner, true, zone)
}

fn visibility(held: &HostedZone, delegation: Option<&DelegationSet>, has_networks: bool) -> Option<Visibility> {
    match (held.config().map(HostedZoneConfig::private_zone), delegation) {
        (Some(true), _) => Some(Visibility::Private),
        (Some(false), _) | (None, Some(_)) => Some(Visibility::Public),
        (None, None) => has_networks.then_some(Visibility::Private),
    }
}

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

fn submitted(change: &ChangeInfo) -> Operation { Operation::new(PROVIDER, change.id().into()) }
