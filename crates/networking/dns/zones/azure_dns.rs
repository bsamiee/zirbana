use core::{future::ready, slice};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource, ResourceType, Revision, Subscription};
use zirbana_accounts::{Discovery, Kind, Lookup, Observation, Operation, Owner, Provider, ProviderError, Submission, Supplier};

use super::record_requests::{list_record_sets, submit_changes};
use super::{Visibility, Zone, ZoneProvider, apex, bare_name, create_once, find_owned_zone, unused};
use crate::changes::{Capabilities, Record, RecordChange};
use crate::errors::DnsError;
use crate::records::presentation::{PresentationFormat, decode, encode};
use crate::records::{RecordKey, RecordSet, relative_name};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const LAYOUTS: &[(RecordType, &str, &[&str])] = &[
    (RecordType::A, "ARecords", &["ipv4Address"]),
    (RecordType::AAAA, "AAAARecords", &["ipv6Address"]),
    (RecordType::CAA, "caaRecords", &["flags", "tag", "value"]),
    (RecordType::CNAME, "CNAMERecord", &["cname"]),
    (RecordType::MX, "MXRecords", &["preference", "exchange"]),
    (RecordType::NS, "NSRecords", &["nsdname"]),
    (RecordType::PTR, "PTRRecords", &["ptrdname"]),
    (RecordType::SRV, "SRVRecords", &["priority", "weight", "port", "target"]),
    (RecordType::TXT, "TXTRecords", &["value"]),
];

// --- [TYPES] ---------------------------------------------------------------------------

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
        let (property, names) = layout(key)?;
        let held = self.records.get(property).filter(|held| !held.is_null());
        let rows = held.into_iter().flat_map(|held| held.as_array().map_or_else(|| slice::from_ref(held), Vec::as_slice));
        RecordSet::from_provider(key, self.ttl, rows.map(|row| decode(key, names, row)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Zone {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "dnsZones", version: "2023-07-01-preview" };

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

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> { unused(account, found).await }
}

#[async_trait]
impl ZoneProvider for Subscription {
    fn record_capabilities(&self, _: &Zone) -> Capabilities { Capabilities { unsupported: &[RecordType::HTTPS, RecordType::SVCB], ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        match self.group {
            Some(_) => stream::once(async move { Supplier::<Zone>::find(self, Lookup::Id(&bare_name(apex))).await }).try_filter_map(|found| ready(Ok(found))).boxed(),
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
        let kinds = |key| LAYOUTS.iter().map(|(kind, ..)| *kind).filter(move |kind| answers(*kind, key));
        let sets = keys.map(|keys| keys.iter().flat_map(|key| kinds(key).map(|kind| url(self, id, &[kind.into(), &relative_name(&key.name, &apex)]))).collect::<Result<BTreeSet<_>, _>>());
        let whole = self.client.list::<Resource<RecordProperties>>(url(self, id, &["all"])?);
        let read = async |set: Url| self.client.resource::<RecordProperties>(&set).await.map(Vec::from_iter);
        let rows = list_record_sets(sets.transpose()?, 100, whole, read).await?;
        let observe = |row: Resource<RecordProperties>| {
            let kind = row.kind.as_deref().and_then(|kind| kind.rsplit('/').next());
            let (name, kind) = row.name.as_deref().zip(kind).ok_or_else(|| row.incomplete())?;
            let key = RecordKey::from_provider(&apex, name, kind, PresentationFormat::ZONE)?;
            let properties = row.properties.unwrap_or_default();
            let is_alias = [&properties.target_resource, &properties.traffic_management_profile].into_iter().flatten().any(|target| target.id.is_some());
            let owner = Owner::among(properties.metadata.iter().flatten());
            let value = (!is_alias).then(|| properties.decode(&key));
            let native = match &value {
                Some(Ok(_)) => json!(properties.metadata),
                _ => json!({
                    "metadata": properties.metadata,
                    "targetResource": properties.target_resource,
                    "trafficManagementProfile": properties.traffic_management_profile,
                    "ttl": properties.ttl,
                    "records": properties.records
                }),
            };
            Ok(Observation { owner, revision: row.etag, ..Record::observe(key, row.id, value, native) })
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.observed.apex()?;
        let requests = changes.iter().map(|change| {
            let key = &change.key;
            let current = held.iter().find(|row| row.observed.key == *key);
            let revision = current.map_or(Ok(Revision::New), |row| row.revision.as_deref().map(Revision::Match).ok_or_else(|| ProviderError::incomplete(PROVIDER, key)))?;
            let body = change.desired.as_ref().map(|set| body(set, current, owner)).transpose()?;
            Ok((url(self, &zone.identity.id, &[key.kind.into(), &relative_name(&key.name, &apex)])?, revision, body))
        });
        let requests = requests.collect::<Result<Vec<_>, DnsError>>()?.into_iter().map(async |(url, revision, body)| {
            let method = body.as_ref().map_or(Method::Delete, |_| Method::Put);
            self.client.change(method, &url, Some(revision), Uuid::new_v4(), body.as_ref()).await
        });
        submit_changes([requests]).await
    }
}

fn layout(key: &RecordKey) -> Result<(&'static str, &'static [&'static str]), DnsError> {
    LAYOUTS.iter().find(|(kind, ..)| *kind == key.kind).map(|&(_, property, names)| (property, names)).ok_or_else(|| DnsError::unsupported(key))
}

fn url(account: &Subscription, zone: &str, record: &[&str]) -> Result<Url, ProviderError> {
    let mut url = account.url(<Zone as Kind<Subscription>>::ENDPOINT, zone)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, zone))?.extend(record);
    Ok(url)
}

fn body(set: &RecordSet, current: Option<&Observation<Record>>, owner: Uuid) -> Result<Value, DnsError> {
    let (key, (property, names)) = (set.key(), layout(set.key())?);
    let held = current.map(|row| PROVIDER.decode::<Option<BTreeMap<String, String>>>(&row.observed.native)).transpose().map_err(ProviderError::unread(key))?;
    let mark = (key.kind != RecordType::TXT || current.is_none()).then(|| (Owner::KEY.to_owned(), owner.to_string()));
    let metadata = held.flatten().into_iter().flatten().chain(mark).collect::<BTreeMap<_, _>>();
    let encoded = |value: &RData| match value {
        RData::TXT(text) => {
            let parts = text.txt_data.iter().map(|part| str::from_utf8(part)).collect::<Result<Vec<_>, _>>();
            Ok(json!({ "value": parts.map_err(DnsError::protocol(format_args!("encode {key} as the text Azure DNS holds")))? }))
        }
        value => encode(value, names).map(Value::Object),
    };
    let rows = set.values().iter().map(encoded).collect::<Result<Vec<_>, DnsError>>()?;
    let records = if key.kind == RecordType::CNAME { rows.into_iter().next().into() } else { Value::Array(rows) };
    Ok(json!({ "properties": { "TTL": set.seconds()?, "metadata": metadata, (property): records } }))
}
