use core::{future::ready, iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource, ResourceType, Revision, Subscription};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Kind, Lookup, Mutations, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier,
};

use super::{Content, Record, Visibility, Zone, ZoneProvider, apex, bare_name, check_unused, create_once, list_record_sets, own_zone};
use crate::capabilities::{Capabilities, Capacity, TtlLimits, Unsupported};
use crate::changes::Write;
use crate::errors::DnsError;
use crate::records::presentation::{PresentationFormat, decode, encode};
use crate::records::{RecordKey, RecordSet, relative_name};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const ZONES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "dnsZones", version: "2023-07-01-preview" };

const TEXT_LENGTH: usize = 4_096;

const TYPES: &[RecordType] = &[
    RecordType::A,
    RecordType::AAAA,
    RecordType::CAA,
    RecordType::CNAME,
    RecordType::DS,
    RecordType::MX,
    RecordType::NAPTR,
    RecordType::NS,
    RecordType::PTR,
    RecordType::SRV,
    RecordType::TLSA,
    RecordType::TXT,
];

const CAPABILITIES: Capabilities = Capabilities { types: Some(TYPES), ownership: Ownership::Writable, ttl: TtlLimits { minimum: 1, lowest: 1, .. }, texts: Some(400), .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneProperties {
    zone_type: Option<String>,
    name_servers: Option<Vec<String>>,
    max_number_of_record_sets: Option<usize>,
    max_number_of_records_per_record_set: Option<usize>,
    number_of_record_sets: Option<usize>,
    signing_keys: Option<Vec<Value>>,
}

#[derive(Default, Serialize, Deserialize)]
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
    fn content(&self, key: &RecordKey) -> Content {
        let target = [&self.target_resource, &self.traffic_management_profile].into_iter().flatten().find_map(|target| target.id.clone());
        target.map_or_else(|| self.decode(key).into(), |target| Content::Alias { target })
    }

    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let (property, names) = layout(key)?;
        let records = self.records.get(property).filter(|records| !records.is_null());
        let rows = records.into_iter().flat_map(|records| records.as_array().map_or_else(|| slice::from_ref(records), Vec::as_slice));
        let flat = |row: &Value| [Some(row), row.get("digest")].into_iter().flatten().filter_map(Value::as_object).flatten().map(|(name, stated)| (name.clone(), stated.clone())).collect::<Value>();
        RecordSet::from_provider(key, self.ttl, rows.map(|row| decode(key, names, &flat(row))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Kind<Subscription> for Zone {
    type Native = Resource<ZoneProperties>;

    const ENDPOINT: ResourceType = ZONES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { CAPABILITIES }

    fn observe(account: &Subscription, native: Resource<ZoneProperties>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let id = native.path()?.to_ascii_lowercase();
        let (name, properties) = native.name.as_deref().zip(native.properties.as_ref()).ok_or_else(|| native.incomplete())?;
        let visibility = match properties.zone_type.as_deref() {
            None | Some("Public") => Some(Visibility::Public),
            Some("Private") => Some(Visibility::Private),
            Some(_) => None,
        };
        let zone = Self { account: Some(account.id.clone()), visibility, ..Self::new(name, Some(PROVIDER), properties.name_servers.iter().flatten()) };
        Ok(Observation { revision: native.etag.clone(), ..Observation::new(&id, &id, native.owner(), Condition::Ready, zone) })
    }

    fn id(_: &Subscription, domain: &&str, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(bare_name(&apex(PROVIDER, domain)?))) }

    async fn find_order(account: &Subscription, domain: &&str, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { own_zone(account, domain, owner).await }

    async fn create(account: &Subscription, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "location": "global", "properties": { "zoneType": "Public" } });
        create_once(account, domain, owner, async |_| account.put::<Self>(&domain, owner, body).await).await
    }

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> { check_unused(account, found).await }
}

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Subscription {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        match self.group {
            Some(_) => stream::once(async move { Supplier::<Zone>::find(self, Lookup::Id(&bare_name(apex))).await }).try_filter_map(|found| ready(Ok(found))).boxed(),
            None => Supplier::<Zone>::list(self),
        }
    }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError> {
        let id = &zone.identity.id;
        let native = <Zone as Kind<Self>>::fetch(self, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let properties = native.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        Ok(Capacity {
            capabilities: Capabilities { values: properties.max_number_of_records_per_record_set, ..CAPABILITIES },
            limit: properties.max_number_of_record_sets,
            used: properties.number_of_record_sets,
            is_signed: properties.signing_keys.is_some_and(|keys| !keys.is_empty()),
            ..
        })
    }

    fn check_values(&self, set: &RecordSet) -> Result<(), DnsError> { body(set, None, None).map(drop) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (&zone.identity.id, zone.observed.apex()?);
        let answers = |kind: RecordType, key: &RecordKey| match kind {
            RecordType::CNAME => key.name != apex,
            RecordType::NS if key.name.is_wildcard() => false,
            RecordType::SOA => key.kind == kind,
            kind => [kind, RecordType::CNAME].contains(&key.kind),
        };
        let kinds = |key| iter::chain(TYPES, &[RecordType::SOA]).copied().filter(move |kind| answers(*kind, key));
        let sets = keys.map(|keys| keys.iter().flat_map(|key| kinds(key).map(|kind| set_url(self, id, &apex, &key.name, kind))).collect::<Result<BTreeSet<_>, _>>());
        let whole = self.client.rows::<Resource<RecordProperties>>(self.below(ZONES, id, &["all"], ZONES.version)?);
        let read = async |set: Url| self.client.resource::<RecordProperties>(&set).await.map(Vec::from_iter);
        let rows = list_record_sets(self.limits(), sets.transpose()?, 100, whole, read).await?;
        let observe = |row: Resource<RecordProperties>| {
            let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next());
            let (name, kind) = row.name.as_deref().zip(kind).ok_or_else(|| row.incomplete())?;
            let key = RecordKey::from_provider(&apex, name, kind, PresentationFormat::ZONE)?;
            let properties = row.properties.unwrap_or_default();
            let owner = Owner::among(properties.metadata.iter().flatten());
            let content = properties.content(&key);
            let record = Record { key, ttl: properties.ttl, content, native: json!(properties) };
            Ok(Observation { owner, revision: row.etag, ..Record::observe(row.id, kind, record) })
        };
        rows.into_iter().map(observe).collect()
    }

    async fn send(&self, zone: &Observation<Zone>, writes: &[Write<'_>], owner: Option<Uuid>) -> Result<Operation, DnsError> {
        let apex = zone.observed.apex()?;
        let requests = writes.iter().map(|Write { key, current, desired }| {
            let revision = current.map_or(Ok(Revision::New), |row| row.revision.as_deref().map(Revision::Match).ok_or_else(|| ProviderError::incomplete(PROVIDER, key)))?;
            let body = desired.as_ref().map(|set| body(set, *current, owner)).transpose()?;
            Ok((set_url(self, &zone.identity.id, &apex, &key.name, key.kind)?, revision, body))
        });
        let requests = requests.collect::<Result<Vec<_>, DnsError>>()?.into_iter().map(async |(url, revision, body)| {
            let method = body.as_ref().map_or(Method::DELETE, |_| Method::PUT);
            self.client.change(method, &url, Some(revision), Uuid::new_v4(), body.as_ref()).await
        });
        Ok(Mutations::new().then_each(requests).await?)
    }

    async fn set_ttl(&self, zone: &Observation<Zone>, row: &Observation<Record>, ttl: u32) -> Result<Operation, ProviderError> {
        let RecordKey { name, kind } = &row.observed.key;
        let url = set_url(self, &zone.identity.id, &apex(PROVIDER, &zone.observed.domain)?, name, *kind)?;
        self.client.change(Method::PATCH, &url, row.revision.as_deref().map(Revision::Match), Uuid::new_v4(), Some(&json!({ "properties": { "TTL": ttl } }))).await
    }
}

// --- [REQUESTS]

fn set_url(account: &Subscription, zone: &str, apex: &Name, name: &Name, kind: RecordType) -> Result<Url, ProviderError> {
    account.below(ZONES, zone, &[kind.into(), &relative_name(name, apex)], ZONES.version)
}

fn body(set: &RecordSet, current: Option<&Observation<Record>>, owner: Option<Uuid>) -> Result<Value, DnsError> {
    let (key, (property, names)) = (set.key(), layout(set.key())?);
    let held = current.map(|row| PROVIDER.decode::<RecordProperties>(&row.observed.native)).transpose().map_err(ProviderError::unread(key))?;
    let mark = owner.filter(|_| key.kind != RecordType::TXT || current.is_none()).map(|owner| (Owner::KEY.to_owned(), owner.to_string()));
    let metadata = held.and_then(|held| held.metadata).into_iter().flatten().chain(mark).collect::<BTreeMap<_, _>>();
    let texts = set.values().iter().filter_map(|value| if let RData::TXT(text) = value { Some(&text.txt_data) } else { None }).collect_vec();
    let length = texts.iter().flat_map(|parts| parts.iter()).map(|part| part.len()).sum::<usize>();
    (length <= TEXT_LENGTH).ok_or_else(|| DnsError::unsupported(key)(Unsupported::Characters { limit: TEXT_LENGTH }))?;
    let read = |part: &[u8]| str::from_utf8(part).map(Value::from).map_err(|_| DnsError::unsupported(key)(Unsupported::Value("the provider takes its text in UTF-8 alone")));
    let digested = |mut fields: Map<String, Value>| {
        let digest = json!({ "algorithmType": fields.remove("algorithmType"), "value": fields.remove("value") });
        fields.into_iter().chain([("digest".to_owned(), digest)]).collect::<Value>()
    };
    let rows = match key.kind {
        RecordType::TXT => texts.iter().map(|parts| Ok(json!({ "value": parts.iter().map(|part| read(part)).collect::<Result<Vec<_>, _>>()? }))).collect::<Result<_, DnsError>>()?,
        RecordType::DS => encode(set, names)?.into_iter().map(digested).collect(),
        _ => encode(set, names)?.into_iter().map(Value::Object).collect::<Vec<_>>(),
    };
    let records = if key.kind == RecordType::CNAME { rows.into_iter().next().into() } else { Value::Array(rows) };
    Ok(json!({ "properties": { "TTL": set.seconds()?, "metadata": metadata, (property): records } }))
}

fn layout(key: &RecordKey) -> Result<(&'static str, &'static [&'static str]), DnsError> {
    Ok(match key.kind {
        RecordType::A => ("ARecords", &["ipv4Address"]),
        RecordType::AAAA => ("AAAARecords", &["ipv6Address"]),
        RecordType::CAA => ("caaRecords", &["flags", "tag", "value"]),
        RecordType::CNAME => ("CNAMERecord", &["cname"]),
        RecordType::DS => ("DSRecords", &["keyTag", "algorithm", "algorithmType", "value"]),
        RecordType::MX => ("MXRecords", &["preference", "exchange"]),
        RecordType::NAPTR => ("NAPTRRecords", &["order", "preference", "flags", "services", "regexp", "replacement"]),
        RecordType::NS => ("NSRecords", &["nsdname"]),
        RecordType::PTR => ("PTRRecords", &["ptrdname"]),
        RecordType::SRV => ("SRVRecords", &["priority", "weight", "port", "target"]),
        RecordType::TLSA => ("TLSARecords", &["usage", "selector", "matchingType", "certAssociationData"]),
        RecordType::TXT => ("TXTRecords", &["value"]),
        _ => return Err(DnsError::unsupported(key)(Unsupported::Type)),
    })
}
