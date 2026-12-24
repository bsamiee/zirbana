use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::TXT;
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::azure::{Page, Resource, ResourceType, Revision, Subscription, resource_url};
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Provider, ProviderError, Submission};

use super::{Visibility, Zone, ZoneProvider};
use crate::changes::{Capabilities, Record, RecordChange, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const DNS_API: &str = "2018-05-01";

const ZONES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "dnsZones", version: DNS_API };

const UNSUPPORTED: [RecordType; 2] = [RecordType::HTTPS, RecordType::SVCB];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZoneProperties {
    zone_type: Option<String>,
    #[serde(default)]
    name_servers: Vec<String>,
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

#[async_trait]
impl ZoneProvider for Subscription {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn zones<'zones>(&'zones self, domain: Option<&'zones str>) -> Discovery<'zones, Zone> {
        match domain.filter(|_| self.group.is_some()) {
            Some(domain) => stream::once(self.read(domain)).try_filter_map(|found| ready(Ok(found))).boxed(),
            None => self.list::<ZoneProperties>(ZONES).map(|native| observed(&native?)).boxed(),
        }
    }

    async fn read(&self, id: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
        self.client.resource::<ZoneProperties>(&url(self, id, &[])?).await?.map(|native| observed(&native)).transpose()
    }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let url = url(self, domain, &[])?;
        let body = json!({ "location": "global", "tags": { (Owner::KEY): owner }, "properties": { "zoneType": "Public" } });
        let operation = self.client.change("create the public DNS zone", Method::Put, &url, Some(Revision::New), owner, Some(&body)).await?;
        Ok(Submission::new(url.path().to_ascii_lowercase(), operation))
    }

    fn marks(&self) -> bool { true }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(ZONES, &found.identity.id, owner).await }

    async fn delete(&self, found: &Observation<Zone>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(ZONES, Method::Delete, found, request, None).await }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (client, id, domain, apex) = (&self.client, &zone.identity.id, &zone.observed.domain, zone.observed.apex()?);
        let direct = keys.filter(|wanted| wanted.iter().all(|key| key.kind != RecordType::CNAME));
        let rows = if let Some(direct) = direct {
            let names = direct.iter().map(|key| relative(&key.name, &apex).map(|name| (key.kind, name))).collect::<Result<BTreeSet<_>, _>>()?;
            let aliases = names.iter().filter(|(_, name)| name != "@").map(|(_, name)| (RecordType::CNAME, name.clone()));
            let lookups = names.iter().cloned().chain(aliases).collect::<BTreeSet<_>>();
            let found = join_all(lookups.iter().map(async |(kind, name)| client.find::<Resource<RecordProperties>>(&url(self, id, &[(*kind).into(), name])?).await))
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            found.into_iter().flatten().collect()
        } else {
            let pages = client.list(url(self, id, &["all"])?, |page: &mut Page<Resource<RecordProperties>>| page.next_link.take());
            pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, ProviderError>))).try_flatten().try_collect::<Vec<_>>().await?
        };
        let observe = |row: Resource<RecordProperties>| {
            let missing = || ProviderError::incomplete(PROVIDER, domain);
            let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next()).ok_or_else(missing)?;
            let key = RecordKey::within(&apex, row.name.as_deref().ok_or_else(missing)?, kind)?;
            let properties = row.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, &key))?;
            let is_plain = properties.target_resource.as_ref().is_none_or(|target| target.as_object().is_some_and(Map::is_empty));
            let owner = Owner::among(properties.metadata.iter().map(|(field, mark)| (field.as_str(), mark.as_str())));
            let value = is_plain.then(|| properties.decode(&key));
            Ok(Observation { owner, revision: row.etag, ..Record::observe(key, row.id, value, json!(properties.metadata)) })
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.observed.apex()?;
        let requests = changes.iter().sorted_by_key(|change| change.desired().is_some()).map(|change| {
            let key = change.key();
            let current = held.iter().find(|row| row.observed.key == *key);
            let metadata = current.map(|row| BTreeMap::<String, String>::deserialize(&row.observed.native)).transpose().map_err(ProviderError::sdk(PROVIDER, "read the held record set"))?;
            let mark = (key.kind != RecordType::TXT || current.is_none()).then(|| (Owner::KEY.to_owned(), owner.to_string()));
            let body = change.desired().map(|set| encode(set, &metadata.into_iter().flatten().chain(mark).collect())).transpose()?;
            Ok((key, url(self, &zone.identity.id, &[key.kind.into(), &relative(&key.name, &apex)?])?, current.and_then(|row| row.revision.as_deref()), body))
        });
        sequence(
            requests
                .collect::<Result<Vec<_>, DnsError>>()?
                .into_iter()
                .map(async |(key, url, etag, body)| {
                    let method = body.as_ref().map_or(Method::Delete, |_| Method::Put);
                    let revision = etag.map_or(Revision::New, Revision::Match);
                    let answer = self.client.change("change the DNS record set", method, &url, Some(revision), Uuid::new_v4(), body.as_ref()).await;
                    answer.map_err(|source| if source.status() == Some(StatusCode::PRECONDITION_FAILED) { DnsError::Stale(key.to_string()) } else { source.into() })
                })
                .collect(),
        )
        .await
    }
}

fn url(account: &Subscription, zone: &str, record: &[&str]) -> Result<Url, ProviderError> {
    let named = |group| ["resourceGroups", group, "providers", ZONES.namespace, ZONES.name, zone].map(str::to_owned);
    let path = match (zone.strip_prefix("/subscriptions/").and_then(|path| path.split_once('/')), &account.group) {
        (Some((_, path)), _) => path.split('/').map(str::to_owned).collect(),
        (None, Some(group)) => named(group).to_vec(),
        (None, None) => return Err(PROVIDER.refuse(zone, "naming it needs a resource group")),
    };
    resource_url(&account.id, &path.iter().map(String::as_str).chain(record.iter().copied()).collect::<Vec<_>>(), DNS_API)
}

fn observed(native: &Resource<ZoneProperties>) -> Result<Observation<Zone>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a DNS zone"));
    let ((id, name), properties) = native.id.as_deref().zip(native.name.as_deref()).zip(native.properties.as_ref()).ok_or_else(missing)?;
    let visibility = match properties.zone_type.as_deref() {
        Some("Public") => Some(Visibility::Public),
        Some("Private") => Some(Visibility::Private),
        _ => None,
    };
    let id = id.to_ascii_lowercase();
    let zone = Zone { visibility, ..Zone::new(name, Some(PROVIDER), &properties.name_servers) };
    Ok(Observation { revision: native.etag.clone(), ..Observation::new(&id, &id, native.owner(), true, zone) })
}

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
