use core::fmt::Write;
use std::collections::BTreeSet;

use aws_sdk_route53::Client;
use aws_sdk_route53::error::ProvideErrorMetadata;
use aws_sdk_route53::types::{Change, ChangeAction, ChangeBatch, DelegationSet, HostedZoneConfig, ResourceRecord, ResourceRecordSet, RrType};
use backon::{ExponentialBuilder, Retryable};
use futures::{TryStreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::dns::Route53Zone;
use zirbana_document::identity::ZoneId;
use zirbana_document::names::VariableName;

use super::records::{Live, exact_rows, exact_set, keep_native, presentation, sequence};
use super::zones::{Located, route53_zone};
use super::{Authority, ChangeId, ChangeStatus, Concurrency, Edit, Name, Observation, RecordKey, RecordType, Visibility, absolute, confirmed, failed, observed};
use crate::error::VendorsError;

fn provider_name(raw: &str) -> Result<Name, VendorsError> {
    let mut chars = raw.chars();
    let mut text = String::with_capacity(raw.len());
    while let Some(character) = chars.next() {
        match character {
            '\\' => {
                let octal = chars.by_ref().take(3).collect::<String>();
                let byte = u8::from_str_radix(&octal, 8).map_err(|error| super::records::failed("decode a Route 53 name escape", error))?;
                write!(text, "\\{byte:03}").map_err(|error| super::records::failed("render a Route 53 name escape", error))?;
            }
            character => text.push(character),
        }
    }
    absolute(&text).map_err(|error| super::records::failed("decode a Route 53 DNS name", error))
}

pub(super) struct Aws {
    client: Client,
    zone: String,
}

pub(super) async fn aws(zone: &Route53Zone, config: aws_types::SdkConfig) -> Result<(Observation, Aws), VendorsError> {
    fn identifier(text: &str) -> &str { text.strip_prefix("/hostedzone/").unwrap_or(text) }

    const PROVIDER: &str = "Route 53";
    let client = Client::new(&config);
    let expected = identifier(&zone.hosted_zone);
    let response = client.get_hosted_zone().id(expected).send().await.map_err(failed(&zone.id, "read the Route 53 hosted zone"))?;
    let found = response.hosted_zone().ok_or_else(|| VendorsError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "hosted zone" })?;
    confirmed(&zone.id, PROVIDER, found.name())?;
    let actual = identifier(found.id());
    (actual == expected).then_some(()).ok_or_else(|| VendorsError::Locator { provider: PROVIDER, zone: zone.id.clone(), expected: expected.to_owned(), actual: actual.to_owned() })?;
    let delegation = response.delegation_set();
    let visibility = match (found.config().map(HostedZoneConfig::private_zone), delegation, response.vpcs()) {
        (Some(true), _, _) | (None, None, [_, ..]) => Some(Visibility::Private),
        (Some(false), _, _) | (None, Some(_), _) => Some(Visibility::Public),
        (None, None, []) => None,
    };
    let authority = Authority::Aws { zone: actual.to_owned() };
    let names = delegation.into_iter().flat_map(DelegationSet::name_servers);
    Ok((observed(&zone.id, authority, visibility, names), Aws { client, zone: actual.to_owned() }))
}

pub(super) async fn locate_aws(config: aws_types::SdkConfig, id: &ZoneId, region: Option<&String>, credential: Option<&VariableName>) -> Result<Option<Located>, VendorsError> {
    let client = Client::new(&config);
    let domain = id.domain.as_ref();
    let zones = stream::try_unfold(Some((domain.to_owned(), None::<String>)), async |cursor| match cursor {
        None => Ok::<_, VendorsError>(None),
        Some((start, previous_zone)) => {
            let request = client.list_hosted_zones_by_name().dns_name(&start).set_hosted_zone_id(previous_zone.clone());
            let page = request.send().await.map_err(|source| super::records::failed("find a public Route 53 hosted zone", source))?;
            let next = match (page.is_truncated(), page.next_dns_name(), page.next_hosted_zone_id()) {
                (true, Some(name), Some(next_zone)) if name.trim_end_matches('.').eq_ignore_ascii_case(domain) => {
                    let following = (name.to_owned(), Some(next_zone.to_owned()));
                    (following != (start, previous_zone)).then_some(Some(following)).ok_or_else(|| super::records::failed("continue the Route 53 hosted-zone listing", "repeated cursor"))?
                }
                (true, None, _) | (true, _, None) => return Err(super::records::failed("continue the Route 53 hosted-zone listing", "missing cursor")),
                _ => None,
            };
            let candidates =
                page.hosted_zones.into_iter().filter(|zone| zone.name().trim_end_matches('.').eq_ignore_ascii_case(domain) && zone.config().is_none_or(|settings| !settings.private_zone()));
            Ok(Some((stream::iter(candidates.map(Ok::<_, VendorsError>)), next)))
        }
    })
    .try_flatten()
    .try_collect::<Vec<_>>()
    .await?;
    match zones.as_slice() {
        [] => Ok(None),
        [found] => {
            let zone = route53_zone(id, region, credential, found.id());
            let (observation, _) = aws(&zone, config).await?;
            (observation.visibility == Some(Visibility::Public)).then_some(()).ok_or_else(|| VendorsError::OccupiedZone(id.clone()))?;
            Ok(Some(Located { zone: zirbana_document::dns::Zone::Aws(zone), observation, operation: found.caller_reference().parse().ok() }))
        }
        _ => Err(VendorsError::AmbiguousZone(id.clone())),
    }
}

pub(super) async fn create_aws(
    config: aws_types::SdkConfig,
    id: &ZoneId,
    region: Option<&String>,
    credential: Option<&VariableName>,
    operation: Uuid,
) -> Result<(zirbana_document::dns::Zone, Option<ChangeId>, Observation), VendorsError> {
    let client = Client::new(&config);
    let response =
        client.create_hosted_zone().name(id.domain.as_ref()).caller_reference(operation.to_string()).send().await.map_err(crate::error::aws_mutation("create a public Route 53 hosted zone"))?;
    let found = response.hosted_zone().ok_or_else(|| super::records::failed("identify the new Route 53 hosted zone", "missing zone").unconfirmed())?;
    confirmed(id, "Route 53", found.name()).map_err(VendorsError::unconfirmed)?;
    let zone = route53_zone(id, region, credential, found.id());
    let receipt = response.change_info().map(|change| ChangeId::Route53(change.id().to_owned()));
    let native = found.id().strip_prefix("/hostedzone/").unwrap_or(found.id());
    let names = response.delegation_set().into_iter().flat_map(DelegationSet::name_servers);
    let observation = observed(id, Authority::Aws { zone: native.to_owned() }, Some(Visibility::Public), names);
    Ok((zirbana_document::dns::Zone::Aws(zone), receipt, observation))
}

impl Aws {
    pub(super) async fn status(&self, id: &str) -> Result<ChangeStatus, VendorsError> {
        let change = self.client.get_change().id(id).send().await.map_err(|source| super::records::failed("read the Route 53 DNS change", source))?;
        Ok(match change.change_info().map(aws_sdk_route53::types::ChangeInfo::status) {
            Some(aws_sdk_route53::types::ChangeStatus::Pending) => ChangeStatus::Pending,
            Some(aws_sdk_route53::types::ChangeStatus::Insync) => ChangeStatus::Serving,
            _ => ChangeStatus::Unknown,
        })
    }

    async fn list(&self, name: &Name) -> Result<Vec<ResourceRecordSet>, VendorsError> {
        let name_text = name.to_ascii();
        let first = Some((name_text, None, None));
        stream::try_unfold(first, async |cursor| match cursor {
            None => Ok::<_, VendorsError>(None),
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
                    .map_err(|source| super::records::failed("list Route 53 record sets", source))?;
                let next = if page.is_truncated {
                    let returned = page.next_record_name.ok_or_else(|| super::records::failed("continue the Route 53 record set listing", "missing cursor"))?;
                    let returned_name = provider_name(&returned)?;
                    if returned_name == *name {
                        let next = (returned, page.next_record_type, page.next_record_identifier);
                        (next != (start, kind, identifier)).then_some(Some(next)).ok_or_else(|| super::records::failed("continue the Route 53 record set listing", "repeated cursor"))?
                    } else {
                        None
                    }
                } else {
                    None
                };
                let rows = page.resource_record_sets;
                Ok(Some((stream::iter(rows.into_iter().map(Ok)), next)))
            }
        })
        .try_flatten()
        .try_collect()
        .await
    }
}

impl super::Driver for Aws {
    type Native = ResourceRecordSet;
    const CONCURRENCY: Concurrency = Concurrency::ConditionalBatch;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, VendorsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let rows = futures::future::join_all(names.into_iter().map(|name| self.list(name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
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

    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, VendorsError> {
        let fail = |source| super::records::failed("build a Route 53 DNS change", source);
        let measure = |action, record: ResourceRecordSet| {
            let count = record.resource_records().len();
            let size = record.resource_records().iter().map(|rr| rr.value().chars().count()).sum::<usize>();
            let name = provider_name(record.name())?.to_ascii().to_ascii_lowercase();
            let change = Change::builder().action(action).resource_record_set(record).build().map_err(fail)?;
            Ok((name, (count, size, change)))
        };
        let deletes = keep_native(edits, live).map(|row| measure(ChangeAction::Delete, row));
        let creates = edits.iter().filter_map(Edit::desired).map(|set| {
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
        let grouped = deletes.chain(creates).collect::<Result<Vec<_>, VendorsError>>()?.into_iter().into_group_map().into_iter().sorted_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let mut batches = Vec::new();
        let mut batch = Vec::new();
        let (mut elements, mut characters) = (0, 0);
        for (name, group) in grouped {
            let count = group.iter().map(|(count, _, _)| count).sum::<usize>();
            let size = group.iter().map(|(_, size, _)| size).sum::<usize>();
            if count > 1_000 || size > 32_000 {
                return Err(super::records::failed("fit one Route 53 record name in a change batch", format!("{name} needs {count} records and {size} characters")));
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
        let requests = batches.into_iter().map(|changes| ChangeBatch::builder().comment(owner).set_changes(Some(changes)).build().map_err(fail)).collect::<Result<Vec<_>, _>>()?;
        sequence(requests, async |changes| {
            let request = self.client.change_resource_record_sets().hosted_zone_id(&self.zone).change_batch(changes);
            let result = (async || request.clone().send().await)
                .retry(ExponentialBuilder::default().with_jitter())
                .when(|source| source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("PriorRequestNotComplete"))
                .await
                .map_err(crate::error::aws_mutation("change Route 53 record sets"))?;
            result
                .change_info()
                .map(|change| [ChangeId::Route53(change.id().to_owned())])
                .ok_or_else(|| super::records::failed("identify the Route 53 DNS change", "missing change receipt").unconfirmed())
        })
        .await
    }
}
