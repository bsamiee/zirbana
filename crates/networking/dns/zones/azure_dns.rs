use core::future::ready;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::TXT;
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource, ResourceType, Revision, Subscription};
use zirbana_accounts::rest::{Kind, Rest};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, made, unused};
use crate::changes::{Capabilities, Record, RecordChange, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::presentation::TextForm;
use crate::records::{RecordKey, RecordSet, Ttl, absolute, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const ZONES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "dnsZones", version: "2023-07-01-preview" };

const CONCURRENT_READS: usize = 16;

const UNSUPPORTED: [RecordType; 2] = [RecordType::HTTPS, RecordType::SVCB];

const LAYOUTS: &[Layout] = &[
    Layout { kind: RecordType::A, property: "ARecords", fields: &[("data", "ipv4Address")] },
    Layout { kind: RecordType::AAAA, property: "AAAARecords", fields: &[("data", "ipv6Address")] },
    Layout { kind: RecordType::CAA, property: "caaRecords", fields: &[("data", "value")] },
    Layout { kind: RecordType::CNAME, property: "CNAMERecord", fields: &[("data", "cname")] },
    Layout { kind: RecordType::MX, property: "MXRecords", fields: &[("priority", "preference"), ("data", "exchange")] },
    Layout { kind: RecordType::NS, property: "NSRecords", fields: &[("data", "nsdname")] },
    Layout { kind: RecordType::PTR, property: "PTRRecords", fields: &[("data", "ptrdname")] },
    Layout { kind: RecordType::SRV, property: "SRVRecords", fields: &[("data", "target")] },
    Layout { kind: RecordType::TXT, property: "TXTRecords", fields: &[] },
];

// --- [TYPES] ---------------------------------------------------------------------------

struct Layout {
    kind: RecordType,
    property: &'static str,
    fields: &'static [(&'static str, &'static str)],
}

impl Layout {
    fn of(key: &RecordKey) -> Result<&'static Self, DnsError> { LAYOUTS.iter().find(|layout| layout.kind == key.kind).ok_or_else(|| DnsError::unsupported(key)) }
}

#[derive(Serialize, Deserialize)]
struct Text {
    value: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZoneProperties {
    zone_type: Option<String>,
    name_servers: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordProperties {
    #[serde(rename = "TTL")]
    ttl: Option<u32>,
    metadata: Option<BTreeMap<String, String>>,
    target_resource: Option<Reference>,
    traffic_management_profile: Option<Reference>,
    #[serde(flatten)]
    records: BTreeMap<String, Value>,
}

impl RecordProperties {
    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let Layout { property, fields, .. } = Layout::of(key)?;
        let ttl = self.ttl.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
        let held = self.records.get(*property).filter(|held| !held.is_null());
        let rows = held.into_iter().flat_map(|held| held.as_array().map_or_else(|| slice::from_ref(held), Vec::as_slice));
        let values = rows.map(|row| match key.kind {
            RecordType::TXT => {
                let Text { value } = PROVIDER.decode(row).map_err(ProviderError::unread(key))?;
                TXT::try_new(value.into_iter().map(String::into_bytes)).map(RData::TXT).map_err(DnsError::protocol(format!("decode {key}")))
            }
            _ => {
                let record = renamed(row, fields.iter().map(|&(shared, native)| (native, shared)));
                PROVIDER.decode::<Fields>(record).map_err(ProviderError::unread(key))?.decode(PROVIDER, key)
            }
        });
        RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), values.collect::<Result<Vec<_>, _>>()?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Zone {
    const ENDPOINT: ResourceType = ZONES;

    fn id(_: &Subscription, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn recover(account: &Subscription, domain: &&str, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        Lookup::Owner(owner).select(PROVIDER, account.serving(&zone_name(domain)?)).await
    }

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let (id, properties) = (native.path()?.to_ascii_lowercase(), native.decode::<ZoneProperties>()?);
        let visibility = match properties.zone_type.as_deref() {
            None | Some("Public") => Some(Visibility::Public),
            Some("Private") => Some(Visibility::Private),
            Some(_) => None,
        };
        let name = native.name.as_deref().ok_or_else(|| native.incomplete())?;
        let zone = Self { visibility, ..Self::new(name, Some(PROVIDER), properties.name_servers.iter().flatten()) };
        Ok(Observation { revision: native.etag.clone(), ..Observation::new(&id, &id, native.owner(), true, zone) })
    }

    async fn create(account: &Subscription, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(made) = made(account, domain, owner).await? {
            return Ok(made);
        }
        account.put::<Self>(&zone_name(domain)?, owner, json!({ "location": "global", "properties": { "zoneType": "Public" } })).await
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(account, found).await?;
        account.erase(ZONES, &found.identity.id, found.revision.as_deref(), request).await
    }
}

#[async_trait]
impl ZoneProvider for Subscription {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> {
        match self.group {
            Some(_) => stream::once(self.find(Lookup::Id(domain))).try_filter_map(|found| ready(Ok(found))).boxed(),
            None => Supplier::<Zone>::list(self),
        }
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (&zone.identity.id, zone.observed.apex()?);
        let answers = |kind: RecordType, key: &RecordKey| match kind {
            RecordType::CNAME => key.name != apex,
            RecordType::NS if key.name.is_wildcard() => false,
            kind => [kind, RecordType::CNAME].contains(&key.kind),
        };
        let rows = match keys {
            None => self.client.list::<Resource<RecordProperties>>(url(self, id, &["all"])?).try_collect::<Vec<_>>().await?,
            Some(keys) => {
                let kinds = |key| LAYOUTS.iter().map(|layout| layout.kind).filter(move |kind| answers(*kind, key));
                let lookups = keys.iter().flat_map(|key| kinds(key).map(move |kind| (kind, &key.name))).collect::<BTreeSet<_>>();
                let urls = lookups.into_iter().map(|(kind, name)| Ok(url(self, id, &[kind.into(), &relative(name, &apex)?])?)).collect::<Result<Vec<_>, DnsError>>()?;
                let found = stream::iter(urls.into_iter().map(async |url| self.client.resource::<RecordProperties>(&url).await)).buffered(CONCURRENT_READS);
                found.try_filter_map(|found| ready(Ok(found))).try_collect::<Vec<_>>().await?
            }
        };
        let observe = |row: Resource<RecordProperties>| {
            let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next());
            let (name, kind) = row.name.as_deref().zip(kind).ok_or_else(|| row.incomplete())?;
            let key = RecordKey::within(&apex, name, kind, TextForm::Bare)?;
            let properties = row.properties.unwrap_or_default();
            let is_plain = [&properties.target_resource, &properties.traffic_management_profile].into_iter().flatten().all(|target| target.id.is_none());
            let owner = Owner::among(properties.metadata.iter().flatten());
            let value = is_plain.then(|| properties.decode(&key));
            Ok(Observation { owner, revision: row.etag, ..Record::observe(key, row.id, value, json!(properties.metadata)) })
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.observed.apex()?;
        let filled = changes.iter().filter_map(RecordChange::desired).map(|set| &set.key().name).collect::<BTreeSet<_>>();
        let leaves_name = |change: &RecordChange| change.desired().is_none() && !filled.contains(&change.key().name);
        let requests = changes.iter().sorted_by_key(|change| (leaves_name(change), change.desired().is_some())).map(|change| {
            let key = change.key();
            let current = held.iter().find(|row| row.observed.key == *key);
            let revision = current.map_or(Ok(Revision::New), |row| row.revision.as_deref().map(Revision::Match).ok_or_else(|| ProviderError::incomplete(PROVIDER, key)))?;
            let body = change.desired().map(|set| encode(set, current, owner)).transpose()?;
            Ok((url(self, &zone.identity.id, &[key.kind.into(), &relative(&key.name, &apex)?])?, revision, body))
        });
        sequence(
            requests
                .collect::<Result<Vec<_>, DnsError>>()?
                .into_iter()
                .map(async |(url, revision, body)| {
                    let method = body.as_ref().map_or(Method::Delete, |_| Method::Put);
                    self.client.change(method, &url, Some(revision), Uuid::new_v4(), body.as_ref()).await.map_err(DnsError::from)
                })
                .collect(),
        )
        .await
    }
}

fn zone_name(domain: &str) -> Result<String, ProviderError> {
    absolute(domain).map(|name| TextForm::Bare.name(&name).trim_end_matches('.').to_owned()).map_err(ProviderError::sdk(PROVIDER, "read the domain"))
}

fn url(account: &Subscription, zone: &str, record: &[&str]) -> Result<Url, ProviderError> {
    let mut url = account.url(ZONES, zone)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, zone))?.extend(record);
    Ok(url)
}

fn encode(set: &RecordSet, current: Option<&Observation<Record>>, owner: Uuid) -> Result<Value, DnsError> {
    let key = set.key();
    let Layout { property, fields, .. } = Layout::of(key)?;
    let held = current.map(|row| PROVIDER.decode::<Option<BTreeMap<String, String>>>(&row.observed.native)).transpose().map_err(ProviderError::unread(key))?;
    let mark = (key.kind != RecordType::TXT || current.is_none()).then(|| (Owner::KEY.to_owned(), owner.to_string()));
    let metadata = held.flatten().into_iter().flatten().chain(mark).collect::<BTreeMap<_, _>>();
    let encoded = |value: &RData| match value {
        RData::TXT(text) => {
            let parts = text.txt_data.iter().map(|part| str::from_utf8(part).map(str::to_owned)).collect::<Result<_, _>>();
            Ok(json!(Text { value: parts.map_err(DnsError::protocol(format!("encode {key} as the text Azure DNS holds")))? }))
        }
        value => Ok(renamed(&json!(Fields::encode(value)?), fields.iter().copied())),
    };
    let rows = set.values().iter().map(encoded).collect::<Result<Vec<_>, DnsError>>()?;
    let records = if key.kind == RecordType::CNAME { rows.into_iter().next().into() } else { Value::Array(rows) };
    Ok(json!({ "properties": { "TTL": set.ttl().seconds(key)?, "metadata": metadata, *property: records } }))
}

fn renamed<'name>(record: &Value, names: impl Iterator<Item = (&'name str, &'name str)>) -> Value {
    let names = names.collect::<BTreeMap<_, _>>();
    record.as_object().into_iter().flatten().map(|(field, value)| (names.get(field.as_str()).copied().unwrap_or(field), value.clone())).collect()
}
