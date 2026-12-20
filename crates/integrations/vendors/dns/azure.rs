use std::collections::{BTreeMap, BTreeSet};

use azure_core::http::headers::ETAG;
use azure_core::http::{Method, Url};
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::{MX, NS, PTR, SRV, TXT};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_document::dns::AzureDnsZone;

use super::records::{Entry, Live, caa, caa_text, read_set, relevant, sequence, supported};
use super::zones::Located;
use super::{Authority, ChangeId, Concurrency, Edit, Name, Observation, RData, RecordKey, RecordType, Ttl, Visibility, absolute, confirmed, failed, observed, relative};
use crate::azure::{Page, Resource, ResourceManager, Revision};
use crate::error::VendorsError;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Zone {
    #[serde(rename = "zoneType")]
    kind: Option<String>,
    #[serde(default)]
    name_servers: Vec<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordSet {
    #[serde(rename = "TTL")]
    ttl: Option<u32>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    #[serde(skip_serializing)]
    fqdn: Option<String>,
    #[serde(skip_serializing)]
    target_resource: Option<Value>,
    #[serde(skip_serializing)]
    traffic_management_profile: Option<Value>,
    #[serde(rename = "ARecords", default, skip_serializing_if = "Vec::is_empty")]
    a_records: Vec<ARecord>,
    #[serde(rename = "AAAARecords", default, skip_serializing_if = "Vec::is_empty")]
    aaaa_records: Vec<AaaaRecord>,
    #[serde(rename = "CNAMERecord", skip_serializing_if = "Option::is_none")]
    cname_record: Option<CnameRecord>,
    #[serde(rename = "caaRecords", default, skip_serializing_if = "Vec::is_empty")]
    caa_records: Vec<CaaRecord>,
    #[serde(rename = "MXRecords", default, skip_serializing_if = "Vec::is_empty")]
    mx_records: Vec<MxRecord>,
    #[serde(rename = "NSRecords", default, skip_serializing_if = "Vec::is_empty")]
    ns_records: Vec<NsRecord>,
    #[serde(rename = "PTRRecords", default, skip_serializing_if = "Vec::is_empty")]
    ptr_records: Vec<PtrRecord>,
    #[serde(rename = "SRVRecords", default, skip_serializing_if = "Vec::is_empty")]
    srv_records: Vec<SrvRecord>,
    #[serde(rename = "TXTRecords", default, skip_serializing_if = "Vec::is_empty")]
    txt_records: Vec<TxtRecord>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ARecord {
    ipv4_address: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AaaaRecord {
    ipv6_address: String,
}

#[derive(Deserialize, Serialize)]
struct CnameRecord {
    cname: String,
}

#[derive(Deserialize, Serialize)]
struct CaaRecord {
    flags: u8,
    tag: String,
    value: String,
}

#[derive(Deserialize, Serialize)]
struct MxRecord {
    preference: u16,
    exchange: String,
}

#[derive(Deserialize, Serialize)]
struct NsRecord {
    nsdname: String,
}

#[derive(Deserialize, Serialize)]
struct PtrRecord {
    ptrdname: String,
}

#[derive(Deserialize, Serialize)]
struct SrvRecord {
    priority: u16,
    weight: u16,
    port: u16,
    target: String,
}

#[derive(Deserialize, Serialize)]
struct TxtRecord {
    value: Vec<String>,
}

pub(super) struct Azure {
    manager: ResourceManager,
    endpoint: Url,
    apex: Name,
}

pub(super) async fn azure(zone: &AzureDnsZone, manager: &ResourceManager) -> Result<(Observation, Azure), VendorsError> {
    let endpoint = azure_endpoint(zone)?;
    let found: Resource<Zone> = manager.get(endpoint.clone()).await?;
    let observation = azure_observation(zone, &endpoint, &found)?;
    let apex = absolute(zone.id.domain.as_ref()).map_err(failed(&zone.id, "read the Azure DNS domain"))?;
    Ok((observation, Azure { manager: manager.clone(), endpoint, apex }))
}

fn azure_endpoint(zone: &AzureDnsZone) -> Result<Url, VendorsError> {
    crate::azure::resource(&zone.subscription, &["resourceGroups", &zone.resource_group, "providers", "Microsoft.Network", "dnsZones", zone.id.domain.as_ref()], "2018-05-01")
}

fn azure_observation(zone: &AzureDnsZone, endpoint: &Url, found: &Resource<Zone>) -> Result<Observation, VendorsError> {
    const PROVIDER: &str = "Azure DNS";
    let expected = endpoint.path();
    let missing = |field| VendorsError::Unreported { provider: PROVIDER, zone: zone.id.clone(), field };
    let resource = found.id.as_ref().ok_or_else(|| missing("resource ID"))?;
    confirmed(&zone.id, PROVIDER, found.name.as_deref().ok_or_else(|| missing("zone name"))?)?;
    resource.eq_ignore_ascii_case(expected).then_some(()).ok_or_else(|| VendorsError::Locator {
        provider: PROVIDER,
        zone: zone.id.clone(),
        expected: expected.to_owned(),
        actual: resource.clone(),
    })?;
    let properties = found.properties.as_ref().ok_or_else(|| missing("zone properties"))?;
    let visibility = properties.kind.as_deref().and_then(|kind| match kind {
        "Public" => Some(Visibility::Public),
        "Private" => Some(Visibility::Private),
        _ => None,
    });
    Ok(observed(&zone.id, Authority::Azure { resource: resource.clone() }, visibility, &properties.name_servers))
}

pub(super) async fn locate_azure(zone: &AzureDnsZone, manager: &ResourceManager) -> Result<Option<Located>, VendorsError> {
    let endpoint = azure_endpoint(zone)?;
    manager
        .find::<Resource<Zone>>(&endpoint)
        .await?
        .map(|found| {
            let observation = azure_observation(zone, &endpoint, &found)?;
            let () = (observation.visibility == Some(Visibility::Public)).then_some(()).ok_or_else(|| VendorsError::OccupiedZone(zone.id.clone()))?;
            let operation = found.tag("operation").and_then(|value| value.parse().ok());
            Ok(Located { zone: zirbana_document::dns::Zone::Azure(zone.clone()), observation, operation })
        })
        .transpose()
}

pub(super) async fn create_azure(zone: &AzureDnsZone, manager: &ResourceManager, operation: Uuid) -> Result<(zirbana_document::dns::Zone, Observation), VendorsError> {
    let endpoint = azure_endpoint(zone)?;
    let body = json!({ "location": "global", "tags": { "operation": operation }, "properties": { "zoneType": "Public" } });
    let response = manager.mutate("create the public DNS zone", Method::Put, &endpoint, Some(Revision::New), Some(operation), Some(&body)).await?;
    let found = zirbana_document::wire::read::<Resource<Zone>>(response.body().as_ref()).map_err(|source| super::records::failed("decode the created Azure DNS zone", source).unconfirmed())?;
    azure_observation(zone, &endpoint, &found).map(|observation| (zirbana_document::dns::Zone::Azure(zone.clone()), observation)).map_err(VendorsError::unconfirmed)
}

#[derive(Serialize)]
struct RecordChange {
    properties: RecordSet,
}

impl Azure {
    fn address(&self, segments: &[&str]) -> Result<Url, VendorsError> {
        let mut endpoint = self.endpoint.clone();
        endpoint.path_segments_mut().map_err(|()| super::records::failed("address the Azure DNS record set", "invalid resource URL"))?.extend(segments);
        Ok(endpoint)
    }

    fn request(&self, edit: &Edit, current: Option<&Resource<RecordSet>>, owner: &str) -> Result<(RecordKey, Url, Option<String>, Option<RecordChange>), VendorsError> {
        let key = edit.key();
        let relative = relative(&key.name, &self.apex).map_err(|source| super::records::failed("form an Azure DNS record name", source))?;
        let endpoint = self.address(&[key.kind.into(), &relative])?;
        let etag = current.map(|row| row.etag.clone().ok_or_else(|| VendorsError::Missing(key.clone()))).transpose()?;
        let body = edit
            .desired()
            .map(|set| {
                let Ttl::Seconds(ttl) = set.ttl() else { return Err(VendorsError::UnsupportedRecord(key.clone())) };
                let mut metadata = current.and_then(|row| row.properties.as_ref()).map_or_default(|properties| properties.metadata.clone());
                if key.kind != RecordType::TXT || current.is_none() {
                    metadata.insert("owner".to_owned(), owner.to_owned());
                }
                let properties = RecordSet { ttl: Some(ttl), metadata, ..RecordSet::default() };
                set.values()
                    .iter()
                    .try_fold(properties, |mut properties, data| {
                        match data {
                            RData::A(address) => properties.a_records.push(ARecord { ipv4_address: address.0.to_string() }),
                            RData::AAAA(address) => properties.aaaa_records.push(AaaaRecord { ipv6_address: address.0.to_string() }),
                            RData::CNAME(target) => properties.cname_record = Some(CnameRecord { cname: target.0.to_ascii() }),
                            RData::CAA(record) => {
                                let (flags, tag, value) = caa_text(record)?;
                                properties.caa_records.push(CaaRecord { flags, tag: tag.to_owned(), value: value.to_owned() });
                            }
                            RData::MX(record) => properties.mx_records.push(MxRecord { preference: record.preference, exchange: record.exchange.to_ascii() }),
                            RData::NS(record) => properties.ns_records.push(NsRecord { nsdname: record.0.to_ascii() }),
                            RData::PTR(record) => properties.ptr_records.push(PtrRecord { ptrdname: record.0.to_ascii() }),
                            RData::SRV(record) => properties.srv_records.push(SrvRecord { priority: record.priority, weight: record.weight, port: record.port, target: record.target.to_ascii() }),
                            RData::TXT(parts) => {
                                let value = parts
                                    .txt_data
                                    .iter()
                                    .map(|part| String::from_utf8(part.to_vec()))
                                    .collect::<Result<_, _>>()
                                    .map_err(|source| super::records::failed("encode Azure DNS TXT strings", source))?;
                                properties.txt_records.push(TxtRecord { value });
                            }
                            _ => return Err(VendorsError::UnsupportedRecord(key.clone())),
                        }
                        Ok(properties)
                    })
                    .map(|properties| RecordChange { properties })
            })
            .transpose()?;
        Ok((key.clone(), endpoint, etag, body))
    }
}

impl super::Driver for Azure {
    type Native = Resource<RecordSet>;
    const CONCURRENCY: Concurrency = Concurrency::ConditionalRecordSet;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, VendorsError> {
        let endpoint = self.address(&["all"])?;
        let names = keys
            .iter()
            .map(|key| &key.name)
            .unique()
            .map(|name| relative(name, &self.apex).map_err(|source| super::records::failed("form an Azure DNS record name", source)))
            .collect::<Result<Vec<_>, _>>()?;
        let pages = futures::future::join_all(names.into_iter().map(async |name| {
            let mut endpoint = endpoint.clone();
            endpoint.query_pairs_mut().append_pair("$recordsetnamesuffix", &name);
            self.manager
                .list::<Page<Resource<RecordSet>>>(endpoint, |page| page.next_link.take())
                .map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, VendorsError>)))
                .try_flatten()
                .try_collect::<Vec<_>>()
                .await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        stream::iter(pages.into_iter().flatten().unique_by(|row| (row.id.clone(), row.name.clone(), row.kind.clone())).map(Ok::<_, VendorsError>))
            .try_filter_map(async move |row| {
                let properties = row.properties.as_ref().ok_or_else(|| super::records::failed("decode an Azure DNS record set", "missing properties"))?;
                let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next()).ok_or_else(|| super::records::failed("decode an Azure DNS record set", "missing record type"))?;
                let name = properties
                    .fqdn
                    .as_deref()
                    .map(absolute)
                    .or_else(|| {
                        row.name.as_deref().map(|name| match name {
                            "@" => Ok(self.apex.clone()),
                            name => Name::parse(name, Some(&self.apex)),
                        })
                    })
                    .ok_or_else(|| super::records::failed("decode an Azure DNS record set", "missing record name"))?
                    .map_err(|source| super::records::failed("decode an Azure DNS record set name", source))?;
                let key = RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) };
                let value = || {
                    let ttl = properties.ttl.ok_or_else(|| VendorsError::Missing(key.clone()))?;
                    let ttl = Ttl::Seconds(ttl);
                    let target = |label: &str| absolute(label).map_err(|source| super::records::failed("decode an Azure DNS record target", source));
                    let decode = |answers: Result<Vec<_>, VendorsError>| answers.and_then(|answers| super::RecordSet::new(key.name.clone(), ttl, answers));
                    match key.kind {
                        RecordType::CAA => decode(properties.caa_records.iter().map(|record| caa(record.flags, &record.tag, &record.value)).collect()),
                        RecordType::MX => decode(properties.mx_records.iter().map(|record| target(&record.exchange).map(|host| RData::MX(MX::new(record.preference, host)))).collect()),
                        RecordType::NS => decode(properties.ns_records.iter().map(|record| target(&record.nsdname).map(|host| RData::NS(NS(host)))).collect()),
                        RecordType::PTR => decode(properties.ptr_records.iter().map(|record| target(&record.ptrdname).map(|host| RData::PTR(PTR(host)))).collect()),
                        RecordType::SRV =>
                            decode(properties.srv_records.iter().map(|record| target(&record.target).map(|host| RData::SRV(SRV::new(record.priority, record.weight, record.port, host)))).collect()),
                        RecordType::A => read_set(&key, ttl, false, properties.a_records.iter().map(|value| value.ipv4_address.as_str()), false),
                        RecordType::AAAA => read_set(&key, ttl, false, properties.aaaa_records.iter().map(|value| value.ipv6_address.as_str()), false),
                        RecordType::CNAME => read_set(&key, ttl, false, properties.cname_record.iter().map(|value| value.cname.as_str()), false),
                        RecordType::TXT => {
                            let records = properties
                                .txt_records
                                .iter()
                                .map(|record| TXT::try_new(record.value.iter().map(String::as_bytes)).map(RData::TXT))
                                .collect::<Result<Vec<_>, _>>()
                                .map_err(|source| super::records::failed("decode Azure DNS TXT strings", source))?;
                            super::RecordSet::new(key.name.clone(), ttl, records)
                        }
                        _ => Err(VendorsError::UnsupportedRecord(key.clone())),
                    }
                };
                if relevant(&key, keys) {
                    let value = (supported(key.kind) && properties.target_resource.is_none() && properties.traffic_management_profile.is_none()).then(value).transpose()?;
                    let owner = properties.metadata.get("owner").cloned();
                    let revision = row.etag.clone();
                    Ok(Some(Live { entry: Entry { key, value, owner, revision }, native: row }))
                } else {
                    Ok(None)
                }
            })
            .try_collect()
            .await
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, VendorsError> {
        let requests = edits
            .iter()
            .filter(|edit| matches!(edit, Edit::Retire(_)))
            .chain(edits.iter().filter(|edit| !matches!(edit, Edit::Retire(_))))
            .map(|edit| self.request(edit, live.iter().find(|row| &row.entry.key == edit.key()).map(|row| &row.native), owner))
            .collect::<Result<Vec<_>, _>>()?;
        sequence(requests, async |(key, endpoint, prior, body)| {
            let method = body.as_ref().map_or(Method::Delete, |_| Method::Put);
            let revision = Some(prior.as_deref().map_or(Revision::New, Revision::Match));
            let response = self.manager.mutate("change the DNS record set", method, &endpoint, revision, None, body.as_ref()).await.map_err(|source| match source.status() {
                Some(reqwest::StatusCode::PRECONDITION_FAILED) => VendorsError::Stale(key),
                _ => source,
            })?;
            let etag = response.headers().get_optional_str(&ETAG).map(str::to_owned).or_else(|| match method {
                Method::Delete => prior,
                _ => zirbana_document::wire::read::<Resource<RecordSet>>(response.body().as_ref()).ok()?.etag,
            });
            Ok([ChangeId::Azure { resource: endpoint.path().to_owned(), etag }])
        })
        .await
    }
}
