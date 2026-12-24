use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_route53::Client;
use aws_sdk_route53::error::{BuildError, ProvideErrorMetadata};
use aws_sdk_route53::operation::get_hosted_zone::GetHostedZoneError;
use aws_sdk_route53::types::{Change, ChangeAction, ChangeBatch, ChangeInfo, ChangeStatus, DelegationSet, HostedZoneConfig, ResourceRecord, ResourceRecordSet, RrType};
use aws_types::SdkConfig;
use backon::{ExponentialBuilder, Retryable};
use futures::future::join_all;
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RecordType};
use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::http::pages;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Visibility, Zone, ZoneProvider, named};
use crate::changes::{Capabilities, ObservedRecord, RecordChange, batched, observations, sequence};
use crate::errors::DnsError;
use crate::records::native::{NativeSet, native_sets, parse_native};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const BATCH_RECORDS: usize = 1_000;
const BATCH_CHARACTERS: usize = 32_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    client: Client,
    hosted_zone: Option<String>,
}

impl Zones {
    #[must_use]
    pub fn new(config: &SdkConfig, hosted_zone: Option<&str>) -> Self { Self { client: Client::new(config), hosted_zone: hosted_zone.map(|id| identifier(id).to_owned()) } }
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, ..Capabilities::default() } }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        let found = match &self.hosted_zone {
            Some(id) => Some(id.clone()),
            None => self.find(domain).await?,
        };
        let Some(id) = found else { return Ok(None) };
        let answer = match self.client.get_hosted_zone().id(&id).send().await {
            Err(source) if source.as_service_error().is_some_and(GetHostedZoneError::is_no_such_hosted_zone) => return Ok(None),
            answer => answer.map_err(read_error("read the Route 53 hosted zone"))?,
        };
        let held = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("hosted zone {id}")))?;
        named(domain, PROVIDER, held.name())?;
        let visibility = match (held.config().map(HostedZoneConfig::private_zone), answer.delegation_set(), answer.vpcs()) {
            (Some(true), ..) | (None, None, [_, ..]) => Some(Visibility::Private),
            (Some(false), ..) | (None, Some(_), _) => Some(Visibility::Public),
            (None, None, []) => None,
        };
        let zone = Zone::new(domain, Some(PROVIDER), id, answer.delegation_set().into_iter().flat_map(DelegationSet::name_servers));
        Ok(Some((Zone { visibility, ..zone }, held.caller_reference().parse().ok())))
    }

    async fn create(&self, domain: &str, request: Uuid) -> Result<(Zone, Option<Operation>), DnsError> {
        let answer = self.client.create_hosted_zone().name(domain).caller_reference(request.to_string()).send().await.map_err(write_error("create a public Route 53 hosted zone"))?;
        let made = answer.hosted_zone().ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
        named(domain, PROVIDER, made.name()).map_err(ProviderError::unconfirmed)?;
        let zone = Zone::new(domain, Some(PROVIDER), identifier(made.id()).to_owned(), answer.delegation_set().into_iter().flat_map(DelegationSet::name_servers));
        Ok((zone, answer.change_info().map(submitted)))
    }

    async fn records(&self, zone: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
        let names = keys.iter().map(|key| &key.name).collect::<BTreeSet<_>>();
        let rows = join_all(names.into_iter().map(|name| self.rows(&zone.id, name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        observations(
            rows.into_iter().flatten(),
            keys,
            |row| Ok(RecordKey { name: absolute(row.name())?, kind: row.r#type().as_str().parse().unwrap_or(RecordType::Unknown(0)) }),
            |row, key| {
                let is_simple = row.set_identifier().is_none() && row.alias_target().is_none() && row.traffic_policy_instance_id().is_none() && row.health_check_id().is_none();
                let data = row.resource_records().iter().map(ResourceRecord::value).collect::<Vec<_>>();
                let ttl = row.ttl().and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, key));
                let value = is_simple.then(|| parse_native(key, ttl?, data.iter().copied())).transpose()?.flatten();
                Ok((value, None, json!(data)))
            },
        )
    }

    async fn change(&self, zone: &Zone, changes: &[RecordChange], held: &[ObservedRecord], owner: &str) -> Result<Vec<Operation>, DnsError> {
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
                    let batch = ChangeBatch::builder().comment(owner).set_changes(Some(batch)).build().map_err(refused)?;
                    let request = self.client.change_resource_record_sets().hosted_zone_id(&zone.id).change_batch(batch);
                    let answer = (async || request.clone().send().await)
                        .retry(ExponentialBuilder::default().with_jitter())
                        .when(|source| source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("PriorRequestNotComplete"))
                        .await;
                    let answer = answer.map_err(write_error("change Route 53 record sets"))?;
                    answer.change_info().map(submitted).map(Some).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed().into())
                })
                .collect(),
        )
        .await
    }

    async fn status(&self, _: &Zone, operation: &Operation) -> Result<Progress, DnsError> {
        let id = operation.receipt::<String>(PROVIDER)?;
        let answer = match self.client.get_change().id(&id).send().await {
            Err(source) if source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchChange") => return Ok(Progress::Expired),
            answer => answer.map_err(read_error("read the Route 53 DNS change"))?,
        };
        match answer.change_info().map(ChangeInfo::status) {
            Some(ChangeStatus::Insync) => Ok(Progress::Finished),
            Some(ChangeStatus::Pending) => Ok(Progress::Pending { after: None }),
            status => Err(ProviderError::sdk(PROVIDER, "read the Route 53 DNS change")(format!("{id} reported {status:?}")).into()),
        }
    }
}

impl Zones {
    async fn find(&self, domain: &str) -> Result<Option<String>, ProviderError> {
        let serves = |name: &str| name.trim_end_matches('.').eq_ignore_ascii_case(domain);
        let zones = pages(PROVIDER, (domain.to_owned(), None::<String>), async |(name, id)| {
            let page = self.client.list_hosted_zones_by_name().dns_name(name).set_hosted_zone_id(id).send().await.map_err(read_error("find a public Route 53 hosted zone"))?;
            let next = page.next_dns_name.filter(|next| page.is_truncated && serves(next)).map(|next| (next, page.next_hosted_zone_id));
            Ok((stream::iter(page.hosted_zones.into_iter().map(Ok)), Ok(next)))
        })
        .try_flatten()
        .try_collect::<Vec<_>>()
        .await?;
        let public = zones.into_iter().filter(|zone| serves(zone.name()) && zone.config().is_none_or(|config| !config.private_zone()));
        public.at_most_one().map(|found| found.map(|zone| identifier(zone.id()).to_owned())).map_err(|_| ProviderError::ambiguous(PROVIDER, domain))
    }

    async fn rows(&self, zone: &str, name: &Name) -> Result<Vec<ResourceRecordSet>, ProviderError> {
        let serves = |row: &str| absolute(row).is_ok_and(|found| found == *name);
        let rows = pages(PROVIDER, (name.to_ascii(), None::<String>, None::<String>), async |(start, start_kind, start_identifier)| {
            let request = self.client.list_resource_record_sets().hosted_zone_id(zone).start_record_name(start);
            let request = request.set_start_record_type(start_kind.as_deref().map(RrType::from)).set_start_record_identifier(start_identifier);
            let page = request.send().await.map_err(read_error("list Route 53 record sets"))?;
            let next =
                page.next_record_name.filter(|next| page.is_truncated && serves(next)).map(|next| (next, page.next_record_type.map(|kind| kind.as_str().to_owned()), page.next_record_identifier));
            Ok((stream::iter(page.resource_record_sets.into_iter().map(Ok)), Ok(next)))
        });
        rows.try_flatten().try_filter(|row| core::future::ready(serves(row.name()))).try_collect().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

fn submitted(change: &ChangeInfo) -> Operation { Operation::new(PROVIDER, change.id().into()) }
