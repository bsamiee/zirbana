use std::collections::BTreeSet;

use aws_sdk_route53::Client;
use aws_sdk_route53::error::{BuildError, ProvideErrorMetadata};
use aws_sdk_route53::operation::get_hosted_zone::GetHostedZoneError;
use aws_sdk_route53::types::{Change, ChangeAction, ChangeBatch, ChangeInfo, ChangeStatus, DelegationSet, HostedZone, HostedZoneConfig, ResourceRecord, ResourceRecordSet, RrType};
use aws_types::SdkConfig;
use backon::{ExponentialBuilder, Retryable};
use futures::future::join_all;
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RecordType};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{CreatedZone, FoundZone, Visibility, Zone, ZoneIdentity, ZoneProvider, named};
use crate::changes::{Capabilities, ChangeId, Concurrency, ProviderRecord, RecordChange, RecordProvider, exact_rows, keep_native, sequence};
use crate::errors::DnsError;
use crate::records::presentation::{exact_set, presentation};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    client: Client,
    hosted_zone: Option<String>,
}

impl Zones {
    #[must_use]
    pub fn new(config: &SdkConfig, hosted_zone: Option<&str>) -> Self { Self { client: Client::new(config), hosted_zone: hosted_zone.map(|id| identifier(id).to_owned()) } }

    async fn describe(&self, domain: &str, id: &str) -> Result<Option<(HostedZone, Zone)>, DnsError> {
        let answer = match self.client.get_hosted_zone().id(id).send().await {
            Err(source) if source.as_service_error().is_some_and(GetHostedZoneError::is_no_such_hosted_zone) => return Ok(None),
            answer => answer.map_err(read_error("read the Route 53 hosted zone"))?,
        };
        let found = answer.hosted_zone.ok_or_else(|| ProviderError::Incomplete { provider: PROVIDER, resource: format!("hosted zone {id}") })?;
        named(domain, PROVIDER, found.name())?;
        let actual = identifier(found.id());
        (actual == id).ok_or_else(|| DnsError::OtherZone { provider: PROVIDER, expected: id.to_owned(), actual: actual.to_owned() })?;
        let visibility = match (found.config().map(HostedZoneConfig::private_zone), &answer.delegation_set, answer.vpcs.as_deref()) {
            (Some(true), ..) | (None, None, Some([_, ..])) => Some(Visibility::Private),
            (Some(false), ..) | (None, Some(_), _) => Some(Visibility::Public),
            (None, None, _) => None,
        };
        let zone = Zone::new(domain, ZoneIdentity::Route53 { zone: actual.to_owned() }, visibility, answer.delegation_set.iter().flat_map(DelegationSet::name_servers));
        Ok(Some((found, zone)))
    }

    async fn find(&self, domain: &str) -> Result<Option<String>, DnsError> {
        let zones = stream::try_unfold(Some((domain.to_owned(), None::<String>)), async |cursor| match cursor {
            None => Ok::<_, DnsError>(None),
            Some((start, previous)) => {
                let request = self.client.list_hosted_zones_by_name().dns_name(&start).set_hosted_zone_id(previous.clone());
                let page = request.send().await.map_err(read_error("find a public Route 53 hosted zone"))?;
                let unfollowed = ProviderError::sdk(PROVIDER, "continue the Route 53 hosted zone listing");
                let next = match (page.is_truncated(), page.next_dns_name(), page.next_hosted_zone_id()) {
                    (true, Some(name), Some(next)) if name.trim_end_matches('.').eq_ignore_ascii_case(domain) => {
                        let following = (name.to_owned(), Some(next.to_owned()));
                        (following != (start, previous)).then_some(Some(following)).ok_or_else(|| unfollowed("repeated cursor"))?
                    }
                    (true, None, _) | (true, _, None) => return Err(unfollowed("missing cursor").into()),
                    _ => None,
                };
                let candidates =
                    page.hosted_zones.into_iter().filter(|zone| zone.name().trim_end_matches('.').eq_ignore_ascii_case(domain) && zone.config().is_none_or(|settings| !settings.private_zone()));
                Ok(Some((stream::iter(candidates.map(Ok::<_, DnsError>)), next)))
            }
        })
        .try_flatten()
        .try_collect::<Vec<_>>()
        .await?;
        match zones.as_slice() {
            [] => Ok(None),
            [found] => Ok(Some(identifier(found.id()).to_owned())),
            _ => Err(DnsError::AmbiguousZone(domain.to_owned())),
        }
    }
}

impl ZoneProvider for Zones {
    type Records = Records;

    async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError> {
        let id = match &self.hosted_zone {
            Some(id) => Some(id.clone()),
            None => self.find(domain).await?,
        };
        match id {
            Some(id) => self.describe(domain, &id).await.map(|found| found.map(|(held, zone)| FoundZone { zone, request: held.caller_reference().parse().ok() })),
            None => Ok(None),
        }
    }

    async fn create(&self, domain: &str, request: Uuid) -> Result<CreatedZone, DnsError> {
        let answer = self.client.create_hosted_zone().name(domain).caller_reference(request.to_string()).send().await.map_err(write_error("create a public Route 53 hosted zone"))?;
        let unconfirmed = |source: DnsError| ProviderError::sdk(PROVIDER, "identify the new Route 53 hosted zone")(source).unconfirmed();
        let found = answer.hosted_zone().ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the new Route 53 hosted zone")("missing zone").unconfirmed())?;
        named(domain, PROVIDER, found.name()).map_err(unconfirmed)?;
        let identity = ZoneIdentity::Route53 { zone: identifier(found.id()).to_owned() };
        let zone = Zone::new(domain, identity, Some(Visibility::Public), answer.delegation_set().into_iter().flat_map(DelegationSet::name_servers));
        Ok(CreatedZone { zone, change: answer.change_info().map(|change| ChangeId::Route53(change.id().to_owned())) })
    }

    async fn open(&self, domain: &str) -> Result<(Zone, Records), DnsError> {
        let id = match &self.hosted_zone {
            Some(id) => Some(id.clone()),
            None => self.find(domain).await?,
        }
        .ok_or_else(|| DnsError::MissingZone(domain.to_owned()))?;
        let (_, zone) = self.describe(domain, &id).await?.ok_or_else(|| DnsError::MissingZone(domain.to_owned()))?;
        Ok((zone, Records { client: self.client.clone(), zone: id }))
    }
}

pub(crate) struct Records {
    client: Client,
    zone: String,
}

impl Records {
    async fn named(&self, name: &Name) -> Result<Vec<ResourceRecordSet>, ProviderError> {
        let name_text = name.to_ascii();
        let first = Some((name_text, None, None));
        stream::try_unfold(first, async |cursor| match cursor {
            None => Ok::<_, ProviderError>(None),
            Some((start, kind, identifier)) => {
                let page = self
                    .client
                    .list_resource_record_sets()
                    .hosted_zone_id(&self.zone)
                    .start_record_name(&start)
                    .set_start_record_type(kind.clone())
                    .set_start_record_identifier(identifier.clone())
                    .send()
                    .await
                    .map_err(read_error("list Route 53 record sets"))?;
                let next = match (page.is_truncated, page.next_record_name) {
                    (true, Some(returned)) if provider_name(&returned).is_ok_and(|returned_name| returned_name == *name) => {
                        let next = (returned, page.next_record_type, page.next_record_identifier);
                        (next != (start, kind, identifier)).then_some(Some(next)).ok_or_else(|| ProviderError::sdk(PROVIDER, "continue the Route 53 record set listing")("repeated cursor"))?
                    }
                    (true, None) => return Err(ProviderError::sdk(PROVIDER, "continue the Route 53 record set listing")("missing cursor")),
                    _ => None,
                };
                let rows = page.resource_record_sets.into_iter().filter(|row| provider_name(row.name()).is_ok_and(|row_name| row_name == *name));
                Ok(Some((stream::iter(rows.map(Ok)), next)))
            }
        })
        .try_flatten()
        .try_collect()
        .await
    }
}

impl RecordProvider for Records {
    type Native = ResourceRecordSet;
    const CAPABILITIES: Capabilities = Capabilities { concurrency: Concurrency::ConditionalBatch, proxies: false, marks_records: false, unsupported: &[] };

    async fn list(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ProviderRecord<ResourceRecordSet>>, DnsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let rows = join_all(names.into_iter().map(|name| self.named(name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| {
                let name = provider_name(row.name())?;
                let kind = row.r#type().as_str().parse().unwrap_or(RecordType::Unknown(0));
                Ok(RecordKey { name, kind })
            },
            |row, key| {
                let simple = row.set_identifier().is_none() && row.alias_target().is_none() && row.traffic_policy_instance_id().is_none() && row.health_check_id().is_none();
                let value = exact_set(key, simple, row.ttl().and_then(|ttl| u32::try_from(ttl).ok()), row.resource_records().iter().map(ResourceRecord::value))?;
                Ok((value, None, row.set_identifier().map(str::to_owned)))
            },
        )
    }

    async fn status(&self, change: &ChangeId) -> Result<Progress, DnsError> {
        let ChangeId::Route53(id) = change else { return Ok(Progress::Expired) };
        let answer = self.client.get_change().id(id).send().await.map_err(read_error("read the Route 53 DNS change"))?;
        match answer.change_info().map(ChangeInfo::status) {
            Some(ChangeStatus::Insync) => Ok(Progress::Finished),
            Some(ChangeStatus::Pending) => Ok(Progress::Pending),
            status => Err(ProviderError::sdk(PROVIDER, "read the Route 53 DNS change")(format!("{id} reported {status:?}")).into()),
        }
    }

    async fn change(&self, changes: &[RecordChange], held: Vec<ProviderRecord<ResourceRecordSet>>, owner: &str) -> Result<Vec<ChangeId>, DnsError> {
        let fail = |source: BuildError| ProviderError::sdk(PROVIDER, "build a Route 53 DNS change")(source);
        let measure = |action, record: ResourceRecordSet| {
            let count = record.resource_records().len();
            let size = record.resource_records().iter().map(|rr| rr.value().chars().count()).sum::<usize>();
            let name = provider_name(record.name())?.to_ascii();
            let change = Change::builder().action(action).resource_record_set(record).build().map_err(fail)?;
            Ok((name, (count, size, change)))
        };
        let deletes = keep_native(changes, held).map(|row| measure(ChangeAction::Delete, row));
        let creates = changes.iter().filter_map(RecordChange::desired).map(|set| {
            let ttl = set.ttl().seconds(set.key())?;
            let records = set.values().iter().map(|data| ResourceRecord::builder().value(presentation(data)).build().map_err(fail)).collect::<Result<_, _>>()?;
            let record = ResourceRecordSet::builder()
                .name(set.key().name.to_ascii())
                .r#type(RrType::from(<&str>::from(set.key().kind)))
                .ttl(ttl.into())
                .set_resource_records(Some(records))
                .build()
                .map_err(fail)?;
            measure(ChangeAction::Create, record)
        });
        let grouped = deletes.chain(creates).collect::<Result<Vec<_>, DnsError>>()?.into_iter().into_group_map().into_iter().sorted_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let mut batches = Vec::new();
        let mut batch = Vec::new();
        let (mut elements, mut characters) = (0, 0);
        for (name, group) in grouped {
            let count = group.iter().map(|(count, _, _)| count).sum::<usize>();
            let size = group.iter().map(|(_, size, _)| size).sum::<usize>();
            if count > 1_000 || size > 32_000 {
                return Err(ProviderError::sdk(PROVIDER, "fit one Route 53 record name in a change batch")(format!("{name} needs {count} records and {size} characters")).into());
            }
            if count + elements > 1_000 || size + characters > 32_000 {
                batches.push(core::mem::take(&mut batch));
                (elements, characters) = (0, 0);
            }
            elements += count;
            characters += size;
            batch.extend(group.into_iter().map(|(_, _, change)| change));
        }
        if !batch.is_empty() {
            batches.push(batch);
        }
        let requests = batches.into_iter().map(|batched| ChangeBatch::builder().comment(owner).set_changes(Some(batched)).build().map_err(fail)).collect::<Result<Vec<_>, _>>()?;
        sequence(requests, async |batched| {
            let request = self.client.change_resource_record_sets().hosted_zone_id(&self.zone).change_batch(batched);
            let result = (async || request.clone().send().await)
                .retry(ExponentialBuilder::default().with_jitter())
                .when(|source| source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("PriorRequestNotComplete"))
                .await
                .map_err(write_error("change Route 53 record sets"))?;
            let change = result.change_info().ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the Route 53 DNS change")("missing change receipt").unconfirmed())?;
            Ok([ChangeId::Route53(change.id().to_owned())])
        })
        .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identifier(id: &str) -> &str { id.strip_prefix("/hostedzone/").unwrap_or(id) }

fn provider_name(raw: &str) -> Result<Name, DnsError> { absolute(raw).map(|name| name.to_lowercase()).map_err(DnsError::protocol("decode a Route 53 DNS name")) }
