use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Scope, Submission, Supplier, cloudflare::Account, http::omit_nulls,
};

use super::changes::{check_unused, submit_changes};
use super::fields::{decode, encode};
use super::separate_records::{row_changes, single_name};
use super::{ApexTtls, Content, Record, Visibility, Zone, ZoneProvider, apex, bare_name};
use crate::capabilities::{Capabilities, Capacity, NativeChange, Quota, RequestLimits, RequestSize, SetLimits, TtlLimits};
use crate::errors::DnsError;
use crate::records::{RecordChange, RecordKey, RecordSet, Ttl, presentation::PresentationFormat};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const INVALID_TTL: u64 = 9_021;

const ACTIVE: &str = "active";

const TYPES: &[RecordType] = &[
    RecordType::A,
    RecordType::AAAA,
    RecordType::CAA,
    RecordType::CNAME,
    RecordType::DS,
    RecordType::HTTPS,
    RecordType::MX,
    RecordType::NAPTR,
    RecordType::NS,
    RecordType::PTR,
    RecordType::SRV,
    RecordType::SSHFP,
    RecordType::SVCB,
    RecordType::TLSA,
    RecordType::TXT,
];

const CAPABILITIES: Capabilities = Capabilities {
    types: TYPES,
    marked_types: TYPES,
    ttl: TtlLimits { minimum: 60, lowest: 30, maximum: Some(86_400), automatic: true },
    set: SetLimits { values: None, texts: None, name_servers: Some(10), characters: Some(8_192), value_characters: None },
    proxies: true,
    flattens_cnames: true,
    separate_records: true,
};

const BATCH: RequestLimits = RequestLimits { additions: None, deletions: None, values: Some(200), characters: None };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ZONES]

#[derive(Deserialize)]
struct NativeZone {
    id: String,
    name: String,
    account: AccountReference,
    #[serde(rename = "type")]
    setup: Option<String>,
    status: Option<String>,
    name_servers: Option<Vec<String>>,
    vanity_name_servers: Option<Vec<String>>,
}

impl NativeZone {
    fn is_served(&self) -> bool { !matches!(self.status.as_deref(), Some("initializing" | "moved")) }

    fn observe(self) -> Result<Observation<Zone>, ProviderError> {
        let is_served = self.is_served();
        let visibility = if self.setup.as_deref() == Some("internal") { Visibility::Private } else { Visibility::Public };
        let servers = [self.vanity_name_servers, self.name_servers].into_iter().flatten().find(|servers| !servers.is_empty());
        let zone = Zone::new(&bare_name(&apex(PROVIDER, &self.name)?), Some(PROVIDER), servers.into_iter().flatten());
        Ok(Observation::new(&self.id, &self.id, None, is_served, Zone { account: Some(self.account.id), status: self.status, visibility: Some(visibility), ..zone }))
    }
}

#[derive(Deserialize)]
struct AccountReference {
    id: String,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(rename = "record_quota")]
    limit: Option<usize>,
    #[serde(rename = "record_usage")]
    used: usize,
}

#[derive(Deserialize)]
struct Dnssec {
    status: Option<String>,
}

#[derive(Deserialize)]
struct Settings {
    ns_ttl: u32,
    soa: StartOfAuthority,
}

#[derive(Deserialize)]
struct StartOfAuthority {
    ttl: u32,
}

impl From<Settings> for ApexTtls {
    fn from(settings: Settings) -> Self { Self { name_servers: settings.ns_ttl, start_of_authority: Some(settings.soa.ttl) } }
}

// --- [RECORDS]

#[derive(Deserialize)]
struct NativeRecord {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    ttl: u32,
    proxied: Option<bool>,
    comment: Option<String>,
    modified_on: Option<String>,
    #[serde(flatten)]
    fields: Value,
}

impl NativeRecord {
    fn content(&self, key: &RecordKey) -> Content {
        let is_managed = self.fields.pointer("/meta/read_only").and_then(Value::as_bool) == Some(true);
        if is_managed { Content::Managed } else { self.decode(key).into() }
    }

    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let names = names(key.kind);
        let fields = self.fields.get("data").filter(|_| !names.contains(&"content")).unwrap_or(&self.fields);
        let ttl = if self.ttl == 1 { Ttl::Automatic } else { Ttl::Seconds(self.ttl) };
        let record = RecordSet::new(key.name.clone(), ttl, [decode(key, names, fields)?])?;
        if self.proxied == Some(true) { record.proxied() } else { Ok(record) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Unrecorded, idempotency: Idempotency::None } }

    fn capabilities(&self) -> Capabilities { CAPABILITIES }

    fn list(&self) -> Discovery<'_, Zone> { observed(zones(self, None, "full,partial,secondary,internal")) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let found = self.client.find::<NativeZone>(["zones", id]).await?;
        let is_selected = found.iter().all(|zone| self.id.as_ref().is_none_or(|selected| *selected == zone.account.id));
        is_selected.ok_or_else(|| PROVIDER.refuse(id, "it belongs to another account than the selected one"))?;
        found.map(NativeZone::observe).transpose()
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": bare_name(&apex(PROVIDER, domain)?), "account": { "id": self.id().await? }, "type": "full" });
        self.client.write::<NativeZone>(self.client.request(Method::POST, ["zones"])?.json(&body)).await.map(|zone| Submission::new(zone.id, None))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_unused(self, found).await?;
        self.client.delete(["zones", &found.identity.id]).await.map(|()| None)
    }
}

async fn zones(Account { client, id }: &Account, name: Option<&str>, setups: &str) -> Result<Vec<NativeZone>, ProviderError> {
    let query = [("account.id", id.as_deref()), ("name", name), ("type", Some(setups)), ("per_page", Some("50"))];
    client.list(|| Ok(client.request(Method::GET, ["zones"])?.query(&query))).await
}

fn observed<'zones>(zones: impl Future<Output = Result<Vec<NativeZone>, ProviderError>> + Send + 'zones) -> Discovery<'zones, Zone> {
    stream::once(zones).map_ok(|zones| stream::iter(zones.into_iter().map(NativeZone::observe))).try_flatten().boxed()
}

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Account {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        observed(async move {
            let zones = zones(self, Some(&bare_name(apex)), "full").await?;
            Ok(zones.into_iter().filter(NativeZone::is_served).max_set_by_key(|zone| zone.status.as_deref() == Some(ACTIVE)))
        })
    }

    async fn capacity(&self, zone: &Observation<Zone>) -> Result<Capacity, DnsError> {
        let id = zone.identity.id.as_str();
        let usage = async { self.client.read::<Usage>(self.client.request(Method::GET, ["zones", id, "dns_records", "usage"])?).await };
        let signing = async { self.client.read::<Dnssec>(self.client.request(Method::GET, ["zones", id, "dnssec"])?).await };
        let (usage, signing) = join(usage, signing).await;
        let Usage { limit, used } = usage?;
        Ok(Capacity {
            capabilities: Capabilities { proxies: zone.observed.status.as_deref().is_none_or(|status| status == ACTIVE), ..CAPABILITIES },
            quota: Quota { limit, used: Some(used) },
            request: RequestLimits::default(),
            protected: BTreeSet::new(),
            is_signed: signing?.status.is_some_and(|status| status != "disabled"),
        })
    }

    fn check_values(&self, set: &RecordSet) -> Result<(), DnsError> { set.values().iter().try_for_each(|value| body(None, (set, value), None).map(drop)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let name = single_name(keys);
        let request = || Ok(self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_records"])?.query(&[("per_page", Some("5000")), ("name.exact", name.as_deref())]));
        let observe = |row: NativeRecord| {
            let key = RecordKey::from_provider(&apex, &format!("{}.", row.name), &row.kind, PresentationFormat::ZONE)?;
            let content = row.content(&key);
            let owner = row.comment.as_deref().and_then(Owner::inscribed);
            let native = match &content {
                Content::Set(_) => json!(row.comment),
                _ => json!({ "comment": row.comment, "type": row.kind, "ttl": row.ttl, "proxied": row.proxied, "fields": row.fields }),
            };
            Ok(Observation { owner, revision: row.modified_on, ..Record::observe(key, Some(row.id), content, native) })
        };
        self.client.list(request).await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], owner: Option<Uuid>) -> Result<Vec<Operation>, DnsError> {
        let rows = row_changes(changes, previous).map(|(key, change)| {
            let (list, body, ttl) = match change {
                EitherOrBoth::Left(row) => ("deletes", json!({ "id": row.identity.id }), None),
                EitherOrBoth::Right(desired) => ("posts", body(None, desired, owner)?, desired.0.ttl().seconds()),
                EitherOrBoth::Both(row, desired) => ("patches", body(Some(row), desired, owner)?, desired.0.ttl().seconds()),
            };
            Ok(NativeChange { key, size: RequestSize { values: 1, ..RequestSize::default() }, native: (ttl.unwrap_or(u32::MAX), (list, body)) })
        });
        let rows = rows.collect::<Result<Vec<_>, DnsError>>()?;
        let shortest = rows.iter().map(|row| (row.native.0, row.key)).min();
        let requests = BATCH.batches(rows, |(ttl, _)| *ttl).map(async |batch| {
            let batch = batch.into_iter().map(|(_, row)| row).into_group_map();
            let request = self.client.request(Method::POST, ["zones", &zone.identity.id, "dns_records", "batch"])?.json(&batch);
            self.client.write::<IgnoredAny>(request).await.map(|_| None)
        });
        submit_changes(self.limits(), [requests]).await.map_err(|error| match (error, shortest) {
            (DnsError::Provider(source), Some((seconds, key))) if source.codes().contains(&INVALID_TTL) =>
                DnsError::Unsupported { key: key.clone(), reason: CAPABILITIES.ttl.refused(seconds), source: Some(Box::new(source)) },
            (error, _) => error,
        })
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> {
        let request = self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_settings"])?;
        Ok(self.client.read::<Settings>(request).await?.into())
    }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError> {
        let current = self.apex_ttls(zone).await?;
        let name_servers = (ttls.name_servers != current.name_servers).then_some(ttls.name_servers);
        let authority = ttls.start_of_authority.filter(|ttl| current.start_of_authority != Some(*ttl));
        let settings = omit_nulls(json!({ "ns_ttl": name_servers, "soa": authority.map(|ttl| json!({ "ttl": ttl })) }));
        let request = (name_servers.is_some() || authority.is_some()).then(async || {
            let request = self.client.request(Method::PATCH, ["zones", &zone.identity.id, "dns_settings"])?.json(&settings);
            self.client.write::<IgnoredAny>(request).await.map(|_| None)
        });
        submit_changes(self.limits(), [request]).await
    }
}

const fn names(kind: RecordType) -> &'static [&'static str] {
    match kind {
        RecordType::CAA => &["flags", "tag", "value"],
        RecordType::DS => &["key_tag", "algorithm", "digest_type", "digest"],
        RecordType::HTTPS | RecordType::SVCB => &["priority", "target", "value"],
        RecordType::MX => &["priority", "content"],
        RecordType::NAPTR => &["order", "preference", "flags", "service", "regex", "replacement"],
        RecordType::SRV => &["priority", "weight", "port", "target"],
        RecordType::SSHFP => &["algorithm", "type", "fingerprint"],
        RecordType::TLSA => &["usage", "selector", "matching_type", "certificate"],
        _ => &["content"],
    }
}

fn body(row: Option<&Observation<Record>>, (set, value): (&RecordSet, &RData), owner: Option<Uuid>) -> Result<Value, DnsError> {
    let key = set.key();
    let RecordKey { name, kind } = key;
    let fields = encode(key, names(*kind), value)?.into_iter().map(|(field, stated)| match stated {
        Value::String(text) if matches!(&*field, "content" | "replacement" | "target") => (field, bare(&text).into()),
        stated => (field, stated),
    });
    let fields = fields.collect::<Map<_, _>>();
    let is_plain = fields.contains_key("content");
    Ok(omit_nulls(json!({
        "id": row.map(|row| &row.identity.id),
        "name": bare_name(name),
        "type": kind,
        "ttl": set.ttl().seconds().unwrap_or(1),
        "proxied": matches!(kind, RecordType::A | RecordType::AAAA | RecordType::CNAME).then_some(set.is_proxied()),
        "comment": owner.filter(|owner| row.is_none_or(|row| !row.is_owned_by(*owner))).map(|owner| Owner::inscribe(row.and_then(|row| row.observed.native.as_str()), owner)),
        "content": fields.get("content"),
        "priority": fields.get("priority").filter(|_| is_plain),
        "data": (!is_plain).then_some(&fields),
    })))
}

fn bare(name: &str) -> &str { name.strip_suffix('.').filter(|label| !label.is_empty()).unwrap_or(name) }
