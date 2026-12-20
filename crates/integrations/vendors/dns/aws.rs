use std::collections::BTreeSet;
use aws_sdk_route53::Client;
use aws_sdk_route53::types::{ChangeAction, ChangeBatch, DelegationSet, HostedZoneConfig, ResourceRecord, ResourceRecordSet, RrType};
use futures::{TryStreamExt, stream};
use uuid::Uuid;
use zirbana_document::dns::Route53Zone;
use zirbana_document::identity::ZoneId;
use zirbana_document::names::VariableName;
use super::records::{Live, exact_rows, exact_set, keep_native, presentation, remote_key};
use super::zones::{Located, route53_zone};
use super::{Authority, ChangeId, ChangeStatus, Concurrency, Edit, LookupError, Name, Observation, RecordError, RecordKey, Visibility, absolute, confirmed, failed, observed};

pub(super) struct Aws {
    client: Client,
    zone: String,
}

pub(super) async fn aws(zone: &Route53Zone, config: aws_types::SdkConfig) -> Result<(Observation, Aws), LookupError> {
    fn identifier(text: &str) -> &str { text.strip_prefix("/hostedzone/").unwrap_or(text) }

    const PROVIDER: &str = "Route 53";
    let client = Client::new(&config);
    let expected = identifier(&zone.hosted_zone);
    let response = client.get_hosted_zone().id(expected).send().await.map_err(failed(&zone.id, "read the Route 53 hosted zone"))?;
    let found = response.hosted_zone().ok_or_else(|| LookupError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field: "hosted zone" })?;
    confirmed(&zone.id, PROVIDER, found.name())?;
    let actual = identifier(found.id());
    (actual == expected).then_some(()).ok_or_else(|| LookupError::Locator { provider: PROVIDER, zone: zone.id.clone(), expected: expected.to_owned(), actual: actual.to_owned() })?;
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

pub(super) async fn locate_aws(config: aws_types::SdkConfig, id: &ZoneId, region: Option<&String>, credential: Option<&VariableName>) -> Result<Option<Located>, RecordError> {
    let client = Client::new(&config);
    let domain = id.domain.as_ref();
    let zones = stream::try_unfold(Some((domain.to_owned(), None::<String>)), async |cursor| match cursor {
        None => Ok::<_, RecordError>(None),
        Some((start, zone_id)) => {
            let request = client.list_hosted_zones_by_name().dns_name(&start).set_hosted_zone_id(zone_id.clone());
            let page = request.send().await.map_err(|source| super::records::failed("find a public Route 53 hosted zone", source))?;
            let next = match (page.is_truncated(), page.next_dns_name(), page.next_hosted_zone_id()) {
                (true, Some(name), Some(id)) if name.trim_end_matches('.').eq_ignore_ascii_case(domain) => {
                    let following = (name.to_owned(), Some(id.to_owned()));
                    (following != (start, zone_id)).then_some(Some(following)).ok_or_else(|| super::records::failed("continue the Route 53 hosted-zone listing", "repeated cursor"))?
                }
                (true, None, _) | (true, _, None) => return Err(super::records::failed("continue the Route 53 hosted-zone listing", "missing cursor")),
                _ => None,
            };
            let candidates: Vec<_> =
                page.hosted_zones.into_iter().filter(|zone| zone.name().trim_end_matches('.').eq_ignore_ascii_case(domain) && zone.config().is_none_or(|config| !config.private_zone())).collect();
            Ok(Some((stream::iter(candidates.into_iter().map(Ok::<_, RecordError>)), next)))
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
            (observation.visibility == Some(Visibility::Public)).then_some(()).ok_or_else(|| RecordError::OccupiedZone(id.clone()))?;
            Ok(Some(Located { zone: zirbana_document::dns::Zone::Aws(zone), observation, operation: found.caller_reference().parse().ok() }))
        }
        _ => Err(RecordError::AmbiguousZone(id.clone())),
    }
}

pub(super) async fn create_aws(
    config: aws_types::SdkConfig,
    id: &ZoneId,
    region: Option<&String>,
    credential: Option<&VariableName>,
    operation: Uuid,
) -> Result<(zirbana_document::dns::Zone, Option<ChangeId>, Observation), RecordError> {
    let client = Client::new(&config);
    let response = client
        .create_hosted_zone()
        .name(id.domain.as_ref())
        .caller_reference(operation.to_string())
        .send()
        .await
        .map_err(|source| super::records::failed("create a public Route 53 hosted zone", source))?;
    let found = response.hosted_zone().ok_or_else(|| super::records::failed("identify the new Route 53 hosted zone", "missing zone"))?;
    confirmed(id, "Route 53", found.name())?;
    let zone = route53_zone(id, region, credential, found.id());
    let receipt = response.change_info().map(|change| ChangeId::Route53(change.id().to_owned()));
    let native = found.id().strip_prefix("/hostedzone/").unwrap_or(found.id());
    let names = response.delegation_set().into_iter().flat_map(DelegationSet::name_servers);
    let observation = observed(id, Authority::Aws { zone: native.to_owned() }, Some(Visibility::Public), names);
    Ok((zirbana_document::dns::Zone::Aws(zone), receipt, observation))
}

impl Aws {
    pub(super) async fn status(&self, id: &str) -> Result<ChangeStatus, RecordError> {
        let change = self.client.get_change().id(id).send().await.map_err(|source| super::records::failed("read the Route 53 DNS change", source))?;
        Ok(match change.change_info().map(aws_sdk_route53::types::ChangeInfo::status) {
            Some(aws_sdk_route53::types::ChangeStatus::Pending) => ChangeStatus::Pending,
            Some(aws_sdk_route53::types::ChangeStatus::Insync) => ChangeStatus::Serving,
            _ => ChangeStatus::Unknown,
        })
    }

    async fn list(&self, name: &Name) -> Result<Vec<ResourceRecordSet>, RecordError> {
        let name_text = name.to_ascii();
        let first = Some((name_text, None, None));
        stream::try_unfold(first, async |cursor| match cursor {
            None => Ok::<_, RecordError>(None),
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
                let next = match page.is_truncated {
                    false => None,
                    true => {
                        let returned = page.next_record_name.ok_or_else(|| super::records::failed("continue the Route 53 record set listing", "missing cursor"))?;
                        let returned_name = absolute(&returned).map_err(|source| super::records::failed("decode the Route 53 cursor name", source))?;
                        match returned_name == *name {
                            true => {
                                let next = (returned, page.next_record_type, page.next_record_identifier);
                                (next != (start, kind, identifier)).then_some(Some(next)).ok_or_else(|| super::records::failed("continue the Route 53 record set listing", "repeated cursor"))?
                            }
                            false => None,
                        }
                    }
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

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, RecordError> {
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let rows = futures::future::try_join_all(names.into_iter().map(|name| self.list(name))).await?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| remote_key(row.name(), row.r#type().as_str()),
            |row, key| {
                let simple = row.set_identifier().is_none() && row.alias_target().is_none() && row.traffic_policy_instance_id().is_none() && row.health_check_id().is_none();
                let value = exact_set(key, simple, row.ttl().and_then(|ttl| u32::try_from(ttl).ok()), row.resource_records().iter().map(ResourceRecord::value))?;
                Ok((value, None, row.set_identifier().map(str::to_owned)))
            },
        )
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, RecordError> {
        let fail = |source| super::records::failed("build a Route 53 DNS change", source);
        let deletes = keep_native(edits, live).map(|row| aws_sdk_route53::types::Change::builder().action(ChangeAction::Delete).resource_record_set(row).build().map_err(fail));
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
            aws_sdk_route53::types::Change::builder().action(ChangeAction::Create).resource_record_set(record).build().map_err(fail)
        });
        let batch = ChangeBatch::builder().comment(owner).set_changes(Some(deletes.chain(creates).collect::<Result<_, _>>()?)).build().map_err(fail)?;
        let result =
            self.client.change_resource_record_sets().hosted_zone_id(&self.zone).change_batch(batch).send().await.map_err(|source| super::records::failed("change Route 53 record sets", source))?;
        let id = result.change_info().map(|change| change.id().to_owned()).ok_or_else(|| super::records::failed("identify the Route 53 DNS change", "missing change receipt"))?;
        Ok(vec![ChangeId::Route53(id)])
    }
}
