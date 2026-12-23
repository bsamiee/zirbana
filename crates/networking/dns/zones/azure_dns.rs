use std::collections::{BTreeMap, BTreeSet};

use azure_core::http::headers::ETAG;
use azure_core::http::{Method, StatusCode, Url};
use futures::future::join_all;
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::{MX, NS, PTR, SRV, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, Page, Resource, Revision, resource_url};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Provider, ProviderError};

use super::{CreatedZone, FoundZone, Visibility, Zone, ZoneIdentity, ZoneProvider, named};
use crate::changes::{Capabilities, ChangeId, Concurrency, ObservedRecord, ProviderRecord, RecordChange, RecordProvider, relevant, sequence};
use crate::errors::DnsError;
use crate::records::presentation::{caa, caa_text, read_set};
use crate::records::{RecordKey, RecordSet, Ttl, absolute, relative, supported};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const DNS_API: &str = "2018-05-01";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    client: Client,
    subscription: String,
    resource_group: String,
}

impl Zones {
    #[must_use]
    pub const fn new(client: Client, subscription: String, resource_group: String) -> Self { Self { client, subscription, resource_group } }

    fn endpoint(&self, domain: &str) -> Result<Url, ProviderError> {
        resource_url(&self.subscription, &["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", "dnsZones", domain], DNS_API)
    }
}

impl ZoneProvider for Zones {
    type Records = Records;

    async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError> {
        let endpoint = self.endpoint(domain)?;
        self.client
            .find::<Resource<ZoneProperties>>(&endpoint)
            .await?
            .map(|found| zone(domain, &endpoint, &found).map(|zone| FoundZone { zone, request: found.tag("operation").and_then(|value| value.parse().ok()) }))
            .transpose()
    }

    async fn create(&self, domain: &str, request: Uuid) -> Result<CreatedZone, DnsError> {
        let endpoint = self.endpoint(domain)?;
        let body = json!({ "location": "global", "tags": { "operation": request }, "properties": { "zoneType": "Public" } });
        let answer = self.client.mutate("create the public DNS zone", Method::Put, &endpoint, Some(Revision::New), Some(request), Some(&body)).await.map_err(|source| match source.status() {
            Some(status) if status.as_u16() == u16::from(StatusCode::PreconditionFailed) => DnsError::OccupiedZone(domain.to_owned()),
            _ => source.into(),
        })?;
        let unconfirmed = |source: DnsError| ProviderError::sdk(PROVIDER, "identify the new Azure DNS zone")(source).unconfirmed();
        let found = parse::<Resource<ZoneProperties>>(answer.body().as_ref()).map_err(|source| ProviderError::sdk(PROVIDER, "decode the new Azure DNS zone")(source).unconfirmed())?;
        let created = zone(domain, &endpoint, &found).map_err(unconfirmed)?;
        (created.visibility == Some(Visibility::Public)).ok_or_else(|| unconfirmed(DnsError::OccupiedZone(domain.to_owned())))?;
        Ok(CreatedZone { zone: created, change: None })
    }

    async fn open(&self, domain: &str) -> Result<(Zone, Records), DnsError> {
        let FoundZone { zone, .. } = self.read(domain).await?.ok_or_else(|| DnsError::MissingZone(domain.to_owned()))?;
        let apex = Box::new(zone.apex()?);
        Ok((zone, Records { client: self.client.clone(), endpoint: self.endpoint(domain)?, apex }))
    }
}

pub(crate) struct Records {
    client: Client,
    endpoint: Url,
    apex: Box<Name>,
}

impl Records {
    fn address(&self, segments: &[&str]) -> Result<Url, DnsError> {
        let mut endpoint = self.endpoint.clone();
        endpoint.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "address the Azure DNS record set")("invalid resource URL"))?.extend(segments);
        Ok(endpoint)
    }

    fn request(&self, change: &RecordChange, current: Option<&Resource<RecordProperties>>, owner: &str) -> Result<(RecordKey, Url, Option<String>, Option<RecordBody>), DnsError> {
        let key = change.key();
        let relative = relative(&key.name, &self.apex)?;
        let endpoint = self.address(&[key.kind.into(), &relative])?;
        let etag = match (change, current) {
            (RecordChange::Delete(_), None) => return Err(DnsError::Stale(key.clone())),
            (_, Some(row)) => Some(row.etag.clone().ok_or_else(|| DnsError::Incomplete(key.clone()))?),
            (_, None) => None,
        };
        let body = change
            .desired()
            .map(|set| {
                let ttl = set.ttl().seconds(key)?;
                let mut metadata = current.and_then(|row| row.properties.as_ref()?.metadata.clone()).unwrap_or_default();
                if key.kind != RecordType::TXT || current.is_none() {
                    metadata.insert("owner".to_owned(), owner.to_owned());
                }
                let properties = RecordProperties { ttl: Some(ttl), metadata: Some(metadata), ..RecordProperties::default() };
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
                                    .map_err(ProviderError::sdk(PROVIDER, "encode Azure DNS TXT strings"))?;
                                properties.txt_records.push(TxtRecord { value });
                            }
                            _ => return Err(DnsError::Unsupported(key.clone())),
                        }
                        Ok(properties)
                    })
                    .map(|properties| RecordBody { properties })
            })
            .transpose()?;
        Ok((key.clone(), endpoint, etag, body))
    }
}

impl RecordProvider for Records {
    type Native = Resource<RecordProperties>;
    const CAPABILITIES: Capabilities = Capabilities { concurrency: Concurrency::ConditionalRecordSet, proxies: false, marks_records: false, unsupported: &[RecordType::HTTPS, RecordType::SVCB] };

    async fn list(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ProviderRecord<Resource<RecordProperties>>>, DnsError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let rows = if keys.iter().any(|key| key.kind == RecordType::CNAME) {
            let endpoint = self.address(&["all"])?;
            self.client
                .list::<Page<Resource<RecordProperties>>>(endpoint, |page| page.next_link.take())
                .map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, DnsError>)))
                .try_flatten()
                .try_collect::<Vec<_>>()
                .await?
        } else {
            let mut lookups = BTreeSet::new();
            for key in keys {
                let name = relative(&key.name, &self.apex)?.to_ascii_lowercase();
                if name != "@" {
                    lookups.insert((RecordType::CNAME, name.clone()));
                }
                lookups.insert((key.kind, name));
            }
            join_all(lookups.into_iter().map(async |(kind, name)| {
                let endpoint = self.address(&[kind.into(), &name])?;
                self.client.find::<Resource<RecordProperties>>(&endpoint).await.map_err(DnsError::from)
            }))
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect()
        };
        rows.into_iter()
            .filter_map(|row| {
                let Some(kind) = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next()) else {
                    return Some(Err(ProviderError::sdk(PROVIDER, "decode an Azure DNS record set")("missing record type").into()));
                };
                let name = match row.properties.as_ref().and_then(|properties| properties.fqdn.as_deref()).map(|fqdn| absolute(fqdn).map(|name| name.to_lowercase())).or_else(|| {
                    row.name.as_deref().map(|name| match name {
                        "@" => Ok(Name::clone(&self.apex)),
                        name => Name::parse(name, Some(&self.apex)).map(|name| name.to_lowercase()),
                    })
                }) {
                    Some(Ok(name)) => name,
                    Some(Err(source)) => return Some(Err(ProviderError::sdk(PROVIDER, "decode an Azure DNS record set name")(source).into())),
                    None => return Some(Err(ProviderError::sdk(PROVIDER, "decode an Azure DNS record set")("missing record name").into())),
                };
                let key = RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) };
                relevant(&key, keys).then(|| {
                    let properties = row.properties.as_ref().ok_or_else(|| ProviderError::sdk(PROVIDER, "decode an Azure DNS record set")("missing properties"))?;
                    let value = (supported(key.kind) && unset(properties.target_resource.as_ref()) && unset(properties.traffic_management_profile.as_ref()))
                        .then(|| decode_set(&key, properties))
                        .transpose()?;
                    let owner = properties.metadata.as_ref().and_then(|metadata| metadata.get("owner")).cloned();
                    let revision = row.etag.clone();
                    Ok(ProviderRecord { observed: ObservedRecord { key, value, owner, revision }, native: row })
                })
            })
            .collect()
    }

    async fn change(&self, changes: &[RecordChange], held: Vec<ProviderRecord<Resource<RecordProperties>>>, owner: &str) -> Result<Vec<ChangeId>, DnsError> {
        let requests = changes
            .iter()
            .filter(|change| matches!(change, RecordChange::Delete(_)))
            .chain(changes.iter().filter(|change| !matches!(change, RecordChange::Delete(_))))
            .map(|change| self.request(change, held.iter().find(|row| &row.observed.key == change.key()).map(|row| &row.native), owner))
            .collect::<Result<Vec<_>, _>>()?;
        sequence(requests, async |(key, endpoint, prior, body)| {
            let (method, revision) = match (body.as_ref(), prior.as_deref()) {
                (Some(_), prior) => (Method::Put, prior.map_or(Revision::New, Revision::Match)),
                (None, Some(etag)) => (Method::Delete, Revision::Match(etag)),
                (None, None) => return Err(DnsError::Stale(key)),
            };
            let response = self.client.mutate("change the DNS record set", method, &endpoint, Some(revision), None, body.as_ref()).await.map_err(|source| match source.status() {
                Some(status) if status.as_u16() == u16::from(StatusCode::PreconditionFailed) => DnsError::Stale(key),
                _ => source.into(),
            })?;
            let etag = response.headers().get_optional_str(&ETAG).filter(|etag| !etag.is_empty()).map(str::to_owned).or_else(|| match method {
                Method::Delete => prior,
                _ => parse::<Resource<RecordProperties>>(response.body().as_ref()).ok()?.etag,
            });
            Ok([ChangeId::AzureDns { resource: endpoint.path().to_owned(), etag }])
        })
        .await
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZoneProperties {
    #[serde(rename = "zoneType")]
    kind: Option<String>,
    #[serde(default)]
    name_servers: Vec<String>,
}

#[derive(Serialize)]
struct RecordBody {
    properties: RecordProperties,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordProperties {
    #[serde(rename = "TTL")]
    ttl: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<BTreeMap<String, String>>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn zone(domain: &str, endpoint: &Url, found: &Resource<ZoneProperties>) -> Result<Zone, DnsError> {
    let expected = endpoint.path();
    let missing = |field| ProviderError::Incomplete { provider: PROVIDER, resource: format!("{field} of {expected}") };
    let resource = found.id.as_ref().ok_or_else(|| missing("the resource ID"))?;
    named(domain, PROVIDER, found.name.as_deref().ok_or_else(|| missing("the name"))?)?;
    resource.eq_ignore_ascii_case(expected).ok_or_else(|| DnsError::OtherZone { provider: PROVIDER, expected: expected.to_owned(), actual: resource.clone() })?;
    let properties = found.properties.as_ref().ok_or_else(|| missing("the properties"))?;
    let visibility = properties.kind.as_deref().and_then(|kind| match kind {
        "Public" => Some(Visibility::Public),
        "Private" => Some(Visibility::Private),
        _ => None,
    });
    Ok(Zone::new(domain, ZoneIdentity::AzureDns { resource: resource.clone() }, visibility, &properties.name_servers))
}

fn unset(value: Option<&Value>) -> bool { value.is_none_or(|value| value.as_object().is_some_and(serde_json::Map::is_empty)) }

fn decode_set(key: &RecordKey, properties: &RecordProperties) -> Result<RecordSet, DnsError> {
    let ttl = Ttl::Seconds(properties.ttl.ok_or_else(|| DnsError::Incomplete(key.clone()))?);
    let target = |label: &str| absolute(label).map_err(DnsError::protocol("decode an Azure DNS record target"));
    let decode = |answers: Result<Vec<_>, DnsError>| answers.and_then(|answers| RecordSet::new(key.name.clone(), ttl, answers));
    match key.kind {
        RecordType::CAA => decode(properties.caa_records.iter().map(|record| caa(record.flags, &record.tag, &record.value)).collect()),
        RecordType::MX => decode(properties.mx_records.iter().map(|record| target(&record.exchange).map(|host| RData::MX(MX::new(record.preference, host)))).collect()),
        RecordType::NS => decode(properties.ns_records.iter().map(|record| target(&record.nsdname).map(|host| RData::NS(NS(host)))).collect()),
        RecordType::PTR => decode(properties.ptr_records.iter().map(|record| target(&record.ptrdname).map(|host| RData::PTR(PTR(host)))).collect()),
        RecordType::SRV => decode(properties.srv_records.iter().map(|record| target(&record.target).map(|host| RData::SRV(SRV::new(record.priority, record.weight, record.port, host)))).collect()),
        RecordType::A => read_set(key, ttl, false, properties.a_records.iter().map(|value| value.ipv4_address.as_str()), false),
        RecordType::AAAA => read_set(key, ttl, false, properties.aaaa_records.iter().map(|value| value.ipv6_address.as_str()), false),
        RecordType::CNAME => read_set(key, ttl, false, properties.cname_record.iter().map(|value| value.cname.as_str()), false),
        RecordType::TXT => {
            let records = properties
                .txt_records
                .iter()
                .map(|record| TXT::try_new(record.value.iter().map(String::as_bytes)).map(RData::TXT))
                .collect::<Result<Vec<_>, _>>()
                .map_err(ProviderError::sdk(PROVIDER, "decode Azure DNS TXT strings"))?;
            RecordSet::new(key.name.clone(), ttl, records)
        }
        _ => Err(DnsError::Unsupported(key.clone())),
    }
}
