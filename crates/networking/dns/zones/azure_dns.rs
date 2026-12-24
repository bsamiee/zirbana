use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use futures::future::join_all;
use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::TXT;
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, Page, Resource, Revision, resource_url};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Visibility, Zone, ZoneProvider, named};
use crate::changes::{Capabilities, ObservedRecord, RecordChange, observations, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, absolute, is_supported, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const DNS_API: &str = "2018-05-01";

const UNSUPPORTED: [RecordType; 2] = [RecordType::HTTPS, RecordType::SVCB];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    pub client: Client,
    pub subscription: String,
    pub resource_group: String,
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        let url = self.url(domain, &[])?;
        let Some(found) = self.client.find::<Resource<ZoneProperties>>(&url).await? else { return Ok(None) };
        named(domain, PROVIDER, found.name.as_deref().unwrap_or_default())?;
        let request = found.tag("operation").and_then(|value| value.parse().ok());
        let properties = found.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, &url))?;
        let visibility = match properties.zone_type.as_deref() {
            Some("Public") => Some(Visibility::Public),
            Some("Private") => Some(Visibility::Private),
            _ => None,
        };
        let zone = Zone::new(domain, Some(PROVIDER), url.path().to_ascii_lowercase(), properties.name_servers);
        Ok(Some((Zone { visibility, ..zone }, request)))
    }

    async fn create(&self, domain: &str, request: Uuid) -> Result<(Zone, Option<Operation>), DnsError> {
        let body = json!({ "location": "global", "tags": { "operation": request }, "properties": { "zoneType": "Public" } });
        let operation = self.client.change("create the public DNS zone", Method::Put, &self.url(domain, &[])?, Some(Revision::New), request, Some(&body)).await?;
        let made = self.read(domain).await.map_err(|source| ProviderError::sdk(PROVIDER, "read the new DNS zone")(source).unconfirmed())?;
        made.map(|(zone, _)| (zone, operation)).ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed().into())
    }

    async fn records(&self, zone: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
        let apex = zone.apex()?;
        let rows = if keys.iter().any(|key| key.kind == RecordType::CNAME) {
            let pages = self.client.list(self.url(&zone.domain, &["all"])?, |page: &mut Page<Resource<RecordProperties>>| page.next_link.take());
            pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, ProviderError>))).try_flatten().try_collect::<Vec<_>>().await?
        } else {
            let names = keys.iter().map(|key| relative(&key.name, &apex).map(|name| (key.kind, name))).collect::<Result<BTreeSet<_>, _>>()?;
            let aliases = names.iter().filter(|(_, name)| name != "@").map(|(_, name)| (RecordType::CNAME, name.clone()));
            let lookups = names.iter().cloned().chain(aliases).collect::<BTreeSet<_>>();
            let found = join_all(lookups.iter().map(async |(kind, name)| self.client.find::<Resource<RecordProperties>>(&self.url(&zone.domain, &[(*kind).into(), name])?).await))
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            found.into_iter().flatten().collect()
        };
        observations(
            rows,
            keys,
            |row| {
                let missing = || ProviderError::incomplete(PROVIDER, &zone.domain);
                let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next()).ok_or_else(missing)?;
                let name = match row.name.as_deref().ok_or_else(missing)? {
                    "@" => apex.clone(),
                    name => absolute(&format!("{name}.{apex}"))?,
                };
                Ok(RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let properties = row.properties.as_ref().ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
                let is_plain = properties.target_resource.as_ref().is_none_or(|target| target.as_object().is_some_and(Map::is_empty));
                let value = (is_plain && is_supported(key.kind)).then(|| properties.decode(key)).transpose()?;
                Ok((value, properties.metadata.get("owner").cloned(), json!({ "etag": row.etag, "metadata": properties.metadata })))
            },
        )
    }

    async fn change(&self, zone: &Zone, changes: &[RecordChange], held: &[ObservedRecord], owner: &str) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.apex()?;
        let requests = changes.iter().sorted_by_key(|change| change.desired().is_some()).map(|change| {
            let key = change.key();
            let current = held.iter().find(|row| row.key == *key).map(|row| Native::deserialize(&row.native)).transpose();
            let current = current.map_err(ProviderError::sdk(PROVIDER, "read the held record set"))?;
            let metadata = current.as_ref().map_or_default(|native| native.metadata.clone());
            let mark = (key.kind != RecordType::TXT || current.is_none()).then(|| ("owner".to_owned(), owner.to_owned()));
            let body = change.desired().map(|set| encode(set, &metadata.into_iter().chain(mark).collect())).transpose()?;
            Ok((key, self.url(&zone.domain, &[key.kind.into(), &relative(&key.name, &apex)?])?, current.map(|native| native.etag), body))
        });
        sequence(
            requests
                .collect::<Result<Vec<_>, DnsError>>()?
                .into_iter()
                .map(async |(key, url, etag, body)| {
                    let method = body.as_ref().map_or(Method::Delete, |_| Method::Put);
                    let revision = etag.as_deref().map_or(Revision::New, Revision::Match);
                    let answer = self.client.change("change the DNS record set", method, &url, Some(revision), Uuid::new_v4(), body.as_ref()).await;
                    answer.map_err(|source| if source.status() == Some(StatusCode::PRECONDITION_FAILED) { DnsError::Stale(key.to_string()) } else { source.into() })
                })
                .collect(),
        )
        .await
    }

    async fn status(&self, _: &Zone, operation: &Operation) -> Result<Progress, DnsError> { Ok(self.client.status(operation).await?) }
}

impl Zones {
    fn url(&self, domain: &str, record: &[&str]) -> Result<Url, ProviderError> {
        let zone = ["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", "dnsZones", domain];
        resource_url(&self.subscription, &zone.iter().chain(record).copied().collect::<Vec<_>>(), DNS_API)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZoneProperties {
    zone_type: Option<String>,
    #[serde(default)]
    name_servers: Vec<String>,
}

#[derive(Deserialize)]
struct Native {
    etag: String,
    metadata: BTreeMap<String, String>,
}

#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordProperties {
    #[serde(rename = "TTL")]
    ttl: Option<u32>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    metadata: BTreeMap<String, String>,
    target_resource: Option<Value>,
    #[serde(flatten)]
    records: BTreeMap<String, Value>,
}

impl RecordProperties {
    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        #[derive(Deserialize)]
        struct Texts {
            value: Vec<String>,
        }
        let (property, _) = layout(key)?;
        let undecoded = ProviderError::sdk(PROVIDER, "decode a DNS record set");
        let ttl = self.ttl.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
        let rows = match self.records.get(property) {
            Some(Value::Array(rows)) => rows.iter().collect(),
            Some(Value::Null) | None => Vec::new(),
            Some(row) => vec![row],
        };
        let values = rows.into_iter().map(|row| match key.kind {
            RecordType::TXT => {
                let texts = Texts::deserialize(row).map_err(&undecoded)?;
                TXT::try_new(texts.value.iter().map(String::as_bytes)).map(RData::TXT).map_err(DnsError::protocol("decode a TXT record"))
            }
            _ => Fields::deserialize(row).map_err(&undecoded)?.decode(PROVIDER, key),
        });
        RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), values.collect::<Result<Vec<_>, _>>()?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn layout(key: &RecordKey) -> Result<(&'static str, &'static str), DnsError> {
    match key.kind {
        RecordType::A => Ok(("ARecords", "ipv4Address")),
        RecordType::AAAA => Ok(("AAAARecords", "ipv6Address")),
        RecordType::CAA => Ok(("caaRecords", "value")),
        RecordType::CNAME => Ok(("CNAMERecord", "cname")),
        RecordType::MX => Ok(("MXRecords", "exchange")),
        RecordType::NS => Ok(("NSRecords", "nsdname")),
        RecordType::PTR => Ok(("PTRRecords", "ptrdname")),
        RecordType::SRV => Ok(("SRVRecords", "target")),
        RecordType::TXT => Ok(("TXTRecords", "value")),
        _ => Err(DnsError::unsupported(key)),
    }
}

fn encode(set: &RecordSet, metadata: &BTreeMap<String, String>) -> Result<Value, DnsError> {
    let key = set.key();
    let (property, field) = layout(key)?;
    let encoded = |value: &RData| match value {
        RData::TXT(text) => {
            let parts = text.txt_data.iter().map(|part| str::from_utf8(part)).collect::<Result<Vec<_>, _>>().map_err(DnsError::protocol("encode a TXT record"))?;
            Ok(json!({ field: parts }))
        }
        value => {
            let Fields { priority, weight, port, flags, tag, data } = Fields::encode(value)?;
            Ok(match key.kind {
                RecordType::CAA => json!({ "flags": flags, "tag": tag, field: data }),
                RecordType::MX => json!({ "preference": priority, field: data }),
                RecordType::SRV => json!({ "priority": priority, "weight": weight, "port": port, field: data }),
                _ => json!({ field: data }),
            })
        }
    };
    let rows = set.values().iter().map(encoded).collect::<Result<Vec<_>, DnsError>>()?;
    let records = if key.kind == RecordType::CNAME { rows.into_iter().next().into() } else { Value::Array(rows) };
    Ok(json!({ "properties": { "TTL": set.ttl().seconds(key)?, "metadata": metadata, property: records } }))
}
