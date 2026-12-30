use core::{future::ready, slice};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource, ResourceType, Revision, Subscription};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Kind, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier};

use super::changes::{check_unused, submit_changes};
use super::fields::{decode, encode, unsupported};
use super::orders::{create_once, find_owned_zone};
use super::record_sets::list_record_sets;
use super::{ApexTtls, Content, Record, Visibility, Zone, ZoneProvider, apex, bare_name};
use crate::capabilities::{Capabilities, Capacity, Quota, RequestLimits, SetLimits, TtlLimits, Unsupported};
use crate::errors::DnsError;
use crate::records::{RecordChange, RecordKey, RecordSet, presentation::PresentationFormat, relative_name};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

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

const CAPABILITIES: Capabilities = Capabilities {
    types: TYPES,
    marked_types: match TYPES.split_last() {
        Some((RecordType::TXT, others)) => others,
        _ => &[],
    },
    ttl: TtlLimits { minimum: 1, lowest: 1, maximum: None, automatic: false },
    set: SetLimits { values: None, texts: Some(400), name_servers: None, characters: None, value_characters: None },
    proxies: false,
    flattens_cnames: false,
    separate_records: false,
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZoneProperties {
    zone_type: Option<String>,
    name_servers: Option<Vec<String>>,
    max_number_of_record_sets: Option<usize>,
    max_number_of_records_per_record_set: Option<usize>,
    number_of_record_sets: Option<usize>,
    signing_keys: Option<Vec<Value>>,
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
    fn content(&self, key: &RecordKey) -> Content {
        let target = [&self.target_resource, &self.traffic_management_profile].into_iter().flatten().find_map(|target| target.id.clone());
        target.map_or_else(|| self.decode(key).into(), |target| Content::Alias { target })
    }

    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let (property, names) = layout(key)?;
        let records = self.records.get(property).filter(|records| !records.is_null());
        let rows = records.into_iter().flat_map(|records| records.as_array().map_or_else(|| slice::from_ref(records), Vec::as_slice));
        let values = rows.map(|row| match key.kind {
            RecordType::DS => {
                let digest = |field: &str| row.get("digest").and_then(|digest| digest.get(field));
                decode(key, names, &json!({ "keyTag": row.get("keyTag"), "algorithm": row.get("algorithm"), "algorithmType": digest("algorithmType"), "value": digest("value") }))
            }
            _ => decode(key, names, row),
        });
        RecordSet::from_provider(key, self.ttl, values)
    }
}

struct ApexSet {
    kind: RecordType,
    ttl: u32,
    url: Url,
    revision: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Kind<Subscription> for Zone {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "dnsZones", version: "2023-07-01-preview" };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { CAPABILITIES }

    fn id(_: &Subscription, domain: &&str, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(bare_name(&apex(PROVIDER, domain)?))) }

    async fn find_order(account: &Subscription, domain: &&str, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { find_owned_zone(account, domain, owner).await }

    async fn observe(account: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let (id, properties) = (native.path()?.to_ascii_lowercase(), native.decode::<ZoneProperties>()?);
        let visibility = match properties.zone_type.as_deref() {
            None | Some("Public") => Some(Visibility::Public),
            Some("Private") => Some(Visibility::Private),
            Some(_) => None,
        };
        let name = native.name.as_deref().ok_or_else(|| native.incomplete())?;
        let zone = Self { account: Some(account.id.clone()), visibility, ..Self::new(name, Some(PROVIDER), properties.name_servers.iter().flatten()) };
        Ok(Observation { revision: native.etag.clone(), ..Observation::new(&id, &id, native.owner(), true, zone) })
    }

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
        let native = self.client.resource::<ZoneProperties>(&url(self, id, &[])?).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let properties = native.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        Ok(Capacity {
            capabilities: Capabilities { set: SetLimits { values: properties.max_number_of_records_per_record_set, ..CAPABILITIES.set }, ..CAPABILITIES },
            quota: Quota { limit: properties.max_number_of_record_sets, used: properties.number_of_record_sets },
            request: RequestLimits::default(),
            protected: BTreeSet::new(),
            is_signed: properties.signing_keys.is_some_and(|keys| !keys.is_empty()),
        })
    }

    fn check_values(&self, set: &RecordSet) -> Result<(), DnsError> { body(set, None, None).map(drop) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, apex) = (&zone.identity.id, zone.observed.apex()?);
        let answers = |kind: RecordType, key: &RecordKey| match kind {
            RecordType::CNAME => key.name != apex,
            RecordType::NS if key.name.is_wildcard() => false,
            kind => [kind, RecordType::CNAME].contains(&key.kind),
        };
        let kinds = |key| CAPABILITIES.types.iter().copied().filter(move |kind| answers(*kind, key));
        let sets = keys.map(|keys| keys.iter().flat_map(|key| kinds(key).map(|kind| url(self, id, &[kind.into(), &relative_name(&key.name, &apex)]))).collect::<Result<BTreeSet<_>, _>>());
        let whole = self.client.rows::<Resource<RecordProperties>>(url(self, id, &["all"])?);
        let read = async |set: Url| self.client.resource::<RecordProperties>(&set).await.map(Vec::from_iter);
        let rows = list_record_sets(self.limits(), sets.transpose()?, 100, whole, read).await?;
        let observe = |row: Resource<RecordProperties>| {
            let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next());
            let (name, kind) = row.name.as_deref().zip(kind).ok_or_else(|| row.incomplete())?;
            let key = RecordKey::from_provider(&apex, name, kind, PresentationFormat::ZONE)?;
            let properties = row.properties.unwrap_or_default();
            let owner = Owner::among(properties.metadata.iter().flatten());
            let content = properties.content(&key);
            let native = match &content {
                Content::Set(_) => json!(properties.metadata),
                _ => json!({
                    "metadata": properties.metadata,
                    "targetResource": properties.target_resource,
                    "trafficManagementProfile": properties.traffic_management_profile,
                    "ttl": properties.ttl,
                    "records": properties.records
                }),
            };
            Ok(Observation { owner, revision: row.etag, ..Record::observe(key, row.id, content, native) })
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], owner: Option<Uuid>) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.observed.apex()?;
        let requests = changes.iter().map(|change| {
            let key = &change.key;
            let current = previous.iter().find(|row| row.observed.key == *key);
            let revision = current.map_or(Ok(Revision::New), |row| row.revision.as_deref().map(Revision::Match).ok_or_else(|| ProviderError::incomplete(PROVIDER, key)))?;
            let body = change.desired.as_ref().map(|set| body(set, current, owner)).transpose()?;
            Ok((url(self, &zone.identity.id, &[key.kind.into(), &relative_name(&key.name, &apex)])?, revision, body))
        });
        let requests = requests.collect::<Result<Vec<_>, DnsError>>()?.into_iter().map(async |(url, revision, body)| {
            let method = body.as_ref().map_or(Method::DELETE, |_| Method::PUT);
            self.client.change(method, &url, Some(revision), Uuid::new_v4(), body.as_ref()).await
        });
        submit_changes(self.limits(), [requests]).await
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> {
        let ttls = apex_sets(self, &zone.identity.id).await?.map(|set| (set.kind, set.ttl));
        ApexTtls::longest(&zone.observed.domain, ttls)
    }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError> {
        let changes = apex_sets(self, &zone.identity.id).await?.into_iter().filter_map(|set| Some((ttls.change(set.kind, set.ttl)?, set)));
        let requests = changes.map(async |(ttl, ApexSet { url, revision, .. })| {
            let body = json!({ "properties": { "TTL": ttl } });
            self.client.change(Method::PATCH, &url, revision.as_deref().map(Revision::Match), Uuid::new_v4(), Some(&body)).await
        });
        submit_changes(self.limits(), [requests]).await
    }
}

// --- [REQUESTS]

async fn apex_sets(account: &Subscription, zone: &str) -> Result<[ApexSet; 2], ProviderError> {
    let read = async |kind: RecordType| {
        let url = url(account, zone, &[kind.into(), "@"])?;
        let missing = || ProviderError::incomplete(PROVIDER, format_args!("the {kind} records of {zone}"));
        let set = account.client.resource::<RecordProperties>(&url).await?.ok_or_else(missing)?;
        let ttl = set.properties.and_then(|properties| properties.ttl).ok_or_else(missing)?;
        Ok::<_, ProviderError>(ApexSet { kind, ttl, url, revision: set.etag })
    };
    let (name_servers, authority) = join(read(RecordType::NS), read(RecordType::SOA)).await;
    Ok([name_servers?, authority?])
}

fn url(account: &Subscription, zone: &str, record: &[&str]) -> Result<Url, ProviderError> {
    let mut url = account.url(<Zone as Kind<Subscription>>::ENDPOINT, zone)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, zone))?.extend(record);
    Ok(url)
}

fn body(set: &RecordSet, current: Option<&Observation<Record>>, owner: Option<Uuid>) -> Result<Value, DnsError> {
    let (key, (property, names)) = (set.key(), layout(set.key())?);
    let held = current.map(|row| PROVIDER.decode::<Option<BTreeMap<String, String>>>(&row.observed.native)).transpose().map_err(ProviderError::unread(key))?;
    let mark = owner.filter(|_| key.kind != RecordType::TXT || current.is_none()).map(|owner| (Owner::KEY.to_owned(), owner.to_string()));
    let metadata = held.flatten().into_iter().flatten().chain(mark).collect::<BTreeMap<_, _>>();
    let length = set.values().iter().map(|value| if let RData::TXT(text) = value { text.txt_data.iter().map(|part| part.len()).sum::<usize>() } else { 0 }).sum::<usize>();
    (length <= TEXT_LENGTH).ok_or_else(|| unsupported(key, Unsupported::Characters { limit: TEXT_LENGTH }))?;
    let encoded = |value: &RData| match (key.kind, value) {
        (_, RData::TXT(text)) => {
            let parts = text.txt_data.iter().map(|part| str::from_utf8(part)).collect::<Result<Vec<_>, _>>();
            parts.map(|parts| json!({ "value": parts })).map_err(|_| unsupported(key, Unsupported::Value("the provider takes its text in UTF-8 alone")))
        }
        (RecordType::DS, value) => encode(key, names, value).map(|fields| {
            let [tag, algorithm, digest_type, digest] = ["keyTag", "algorithm", "algorithmType", "value"].map(|name| fields.get(name));
            json!({ "keyTag": tag, "algorithm": algorithm, "digest": { "algorithmType": digest_type, "value": digest } })
        }),
        (_, value) => encode(key, names, value).map(Value::Object),
    };
    let rows = set.values().iter().map(encoded).collect::<Result<Vec<_>, DnsError>>()?;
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
        _ => return Err(unsupported(key, Unsupported::Type)),
    })
}
