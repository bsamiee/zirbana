use core::iter;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join, stream};
use hickory_resolver::proto::rr::{Name, RecordType};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Submission, Supplier, cloudflare::Account, http::omit_nulls,
};

use super::{ApexTtls, Content, Record, Visibility, Zone, ZoneProvider, apex, bare_name, check_unused, single_name};
use crate::capabilities::{Capabilities, Capacity, RequestLimits, TtlLimits};
use crate::changes::Write;
use crate::errors::DnsError;
use crate::records::presentation::{PresentationFormat, decode, encode};
use crate::records::{RecordKey, RecordSet, Ttl};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const ACTIVE: &str = "active";

const CAPABILITIES: Capabilities = Capabilities {
    ownership: Ownership::Writable,
    ttl: TtlLimits { minimum: 60, lowest: 30, maximum: 86_400, automatic: true },
    name_servers: Some(10),
    characters: Some(8_192),
    transaction: Some(RequestLimits { values: 200, .. }),
    proxies: true,
    flattens_cnames: true,
    separate_records: true,
    ..
};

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
        let condition = Condition::from(self.is_served());
        let visibility = if self.setup.as_deref() == Some("internal") { Visibility::Private } else { Visibility::Public };
        let servers = [self.vanity_name_servers, self.name_servers].into_iter().flatten().find(|servers| !servers.is_empty());
        let zone = Zone::new(&bare_name(&apex(PROVIDER, &self.name)?), Some(PROVIDER), servers.into_iter().flatten());
        Ok(Observation::new(&self.id, &self.id, None, condition, Zone { account: Some(self.account.id), status: self.status, visibility: Some(visibility), ..zone }))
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

// --- [RECORDS]

#[derive(Serialize, Deserialize)]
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
    fn content(&self, key: &RecordKey) -> Content { if self.fields.pointer("/meta/read_only") == Some(&Value::Bool(true)) { Content::Managed } else { self.decode(key).into() } }

    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let names = names(key.kind);
        let fields = self.fields.get("data").filter(|_| !names.contains(&"content")).unwrap_or(&self.fields);
        let ttl = match self.ttl {
            _ if self.proxied == Some(true) => Ttl::Proxied,
            1 => Ttl::Automatic,
            seconds => Ttl::Seconds(seconds),
        };
        RecordSet::new(key.name.clone(), ttl, [decode(key, names, fields)?])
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
        self.client.write::<NativeZone>(Method::POST, ["zones"], &body).await.map(|zone| Submission::new(zone.id, ()))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Operation, ProviderError> {
        check_unused(self, found).await?;
        self.client.delete(["zones", &found.identity.id]).await
    }
}

async fn zones(Account { client, id }: &Account, name: Option<&str>, setups: &str) -> Result<Vec<NativeZone>, ProviderError> {
    let selected = [("account.id", id.as_deref()), ("name", name)].into_iter().filter_map(|(field, value)| Some((field, value?)));
    client.list(["zones"], iter::chain([("type", setups), ("per_page", "50")], selected)).await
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
        let (usage, signing) = join(self.client.get::<Usage>(["zones", id, "dns_records", "usage"], &[]), self.client.get::<Dnssec>(["zones", id, "dnssec"], &[])).await;
        let Usage { limit, used } = usage?;
        Ok(Capacity {
            capabilities: Capabilities { proxies: zone.observed.status.as_deref().is_none_or(|status| status == ACTIVE), ..CAPABILITIES },
            limit,
            used: Some(used),
            is_signed: signing?.status.is_some_and(|status| status != "disabled"),
            ..
        })
    }

    fn check_values(&self, set: &RecordSet) -> Result<(), DnsError> { bodies(None, set, None).map(drop) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (apex, name) = (zone.observed.apex()?, single_name(keys));
        let query = iter::chain([("per_page", "5000")], name.as_deref().map(|name| ("name.exact", name)));
        let observe = |row: NativeRecord| {
            let key = RecordKey::from_provider(&apex, &format!("{}.", row.name), &row.kind, PresentationFormat::ZONE)?;
            let owner = row.comment.as_deref().and_then(Owner::inscribed);
            let content = row.content(&key);
            let record = Record { key, ttl: (row.ttl != 1).then_some(row.ttl), content, native: json!(row) };
            Ok(Observation { owner, revision: row.modified_on, ..Record::observe(Some(row.id), &row.kind, record) })
        };
        self.client.list(["zones", &zone.identity.id, "dns_records"], query).await?.into_iter().map(observe).collect()
    }

    async fn send(&self, zone: &Observation<Zone>, writes: &[Write<'_>], owner: Option<Uuid>) -> Result<Operation, DnsError> {
        let rows = writes.iter().map(|Write { current, desired, .. }| {
            let list = match (current, desired) {
                (Some(_), None) => "deletes",
                (Some(_), Some(_)) => "patches",
                (None, _) => "posts",
            };
            let deletion = current.filter(|_| desired.is_none()).map(|row| json!({ "id": row.identity.id }));
            Ok(desired.as_ref().map(|set| bodies(*current, set, owner)).transpose()?.into_iter().flatten().chain(deletion).map(move |body| (list, body)).collect_vec())
        });
        let batch = rows.collect::<Result<Vec<_>, DnsError>>()?.into_iter().flatten().into_group_map();
        let shortest = writes.iter().filter_map(|write| Some((write.desired.as_ref()?.ttl().seconds()?, write.key))).min();
        self.client.submit(Method::POST, ["zones", &zone.identity.id, "dns_records", "batch"], Some(&batch)).await.map_err(|source| match shortest {
            Some((seconds, key)) if source.codes().contains(&9_021) => DnsError::Unsupported { key: key.clone(), reason: CAPABILITIES.ttl.refused(seconds), source: Some(Box::new(source)) },
            _ => source.into(),
        })
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> {
        let Settings { ns_ttl, soa } = self.client.get(["zones", &zone.identity.id, "dns_settings"], &[]).await?;
        Ok(ApexTtls { name_servers: ns_ttl, start_of_authority: Some(soa.ttl) })
    }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Operation, DnsError> {
        let current = self.apex_ttls(zone).await?;
        let authority = ttls.change(RecordType::SOA, current.start_of_authority.unwrap_or_default());
        let settings = omit_nulls(json!({ "ns_ttl": ttls.change(RecordType::NS, current.name_servers), "soa": authority.map(|ttl| json!({ "ttl": ttl })) }));
        if settings == json!({}) {
            return Ok(Operation::default());
        }
        Ok(self.client.submit(Method::PATCH, ["zones", &zone.identity.id, "dns_settings"], Some(&settings)).await?)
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

fn bodies(row: Option<&Observation<Record>>, set: &RecordSet, owner: Option<Uuid>) -> Result<Vec<Value>, DnsError> {
    let RecordKey { name, kind } = set.key();
    let comment = row.and_then(|row| row.observed.native.get("comment")?.as_str());
    let mark = owner.filter(|owner| row.is_none_or(|row| !row.is_owned_by(*owner))).map(|owner| Owner::inscribe(comment, owner));
    let encoded = encode(set, names(*kind))?.into_iter().map(|fields| {
        let named = fields.into_iter().map(|(field, stated)| {
            let name = stated.as_str().filter(|_| ["content", "replacement", "target"].contains(&field.as_str()));
            let bare = name.and_then(|name| name.strip_suffix('.')).filter(|name| !name.is_empty()).map(Value::from);
            (field, bare.unwrap_or(stated))
        });
        let fields = named.collect::<Map<_, _>>();
        let is_plain = fields.contains_key("content");
        omit_nulls(json!({
            "id": row.map(|row| &row.identity.id),
            "name": bare_name(name),
            "type": kind,
            "ttl": set.ttl().seconds().unwrap_or(1),
            "proxied": (kind.is_ip_addr() || *kind == RecordType::CNAME).then_some(set.is_proxied()),
            "comment": mark,
            "content": fields.get("content"),
            "priority": fields.get("priority").filter(|_| is_plain),
            "data": (!is_plain).then_some(&fields),
        }))
    });
    Ok(encoded.collect())
}
