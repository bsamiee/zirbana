use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Replay, Submission, Supplier, cloudflare::Account, http::omit_nulls};

use super::record_requests::{batch_by_name, individual_record_changes, record_names, submit_changes};
use super::{Visibility, Zone, ZoneProvider, apex, bare_name, unused};
use crate::changes::{Capabilities, Record, RecordChange};
use crate::errors::DnsError;
use crate::records::presentation::{PresentationFormat, decode, encode};
use crate::records::{RecordKey, RecordSet, Ttl};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    account: AccountAnswer,
    plan: Option<Plan>,
    #[serde(rename = "type")]
    setup: Option<String>,
    status: Option<String>,
    name_servers: Option<Vec<String>>,
    vanity_name_servers: Option<Vec<String>>,
}

impl Native {
    fn observe(self) -> Result<Observation<Zone>, ProviderError> {
        let visibility = if matches!(self.setup.as_deref(), Some("partial" | "internal")) { Visibility::Private } else { Visibility::Public };
        let is_served = self.status.as_deref() != Some("initializing");
        let zone = Zone::new(&bare_name(&apex(PROVIDER, &self.name)?), Some(PROVIDER), [self.name_servers, self.vanity_name_servers].into_iter().flatten().flatten());
        Ok(Observation::new(&self.id, &self.id, None, is_served, Zone {
            account: Some(self.account.id),
            status: self.status,
            plan: self.plan.and_then(|plan| plan.legacy_id),
            visibility: Some(visibility),
            ..zone
        }))
    }
}

#[derive(Deserialize)]
struct Plan {
    legacy_id: Option<String>,
}

#[derive(Deserialize)]
struct AccountAnswer {
    id: String,
}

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
    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        (self.fields.pointer("/meta/read_only").and_then(Value::as_bool) != Some(true)).ok_or_else(|| DnsError::refused(key, "another Cloudflare product manages it"))?;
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
    fn list(&self) -> Discovery<'_, Zone> { observed(native(self, None, "full,partial,secondary,internal")) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let found = self.client.find::<Native>(["zones", id]).await?;
        let is_selected = found.iter().all(|zone| self.id.as_ref().is_none_or(|selected| *selected == zone.account.id));
        is_selected.ok_or_else(|| PROVIDER.refuse(id, "it belongs to another account than the selected one"))?;
        found.map(Native::observe).transpose()
    }

    fn replay(&self) -> Replay { Replay::Never }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": bare_name(&apex(PROVIDER, domain)?), "account": { "id": self.id().await? }, "type": "full" });
        self.client.write::<Native>(self.client.request(Method::POST, ["zones"])?.json(&body)).await.map(|zone| Submission::new(zone.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, found).await?;
        self.client.delete(["zones", &found.identity.id]).await.map(|()| None)
    }
}

async fn native(Account { client, id }: &Account, name: Option<&str>, setups: &str) -> Result<Vec<Native>, ProviderError> {
    let query = [("account.id", id.as_deref()), ("name", name), ("type", Some(setups)), ("per_page", Some("50"))];
    client.list(|| Ok(client.request(Method::GET, ["zones"])?.query(&query))).await
}

fn observed<'zones>(zones: impl Future<Output = Result<Vec<Native>, ProviderError>> + Send + 'zones) -> Discovery<'zones, Zone> {
    stream::once(zones).map_ok(|zones| stream::iter(zones.into_iter().map(Native::observe))).try_flatten().boxed()
}

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Account {
    fn record_capabilities(&self, zone: &Zone) -> Capabilities {
        let minimum_ttl = match zone.plan.as_deref() {
            Some("enterprise") => 30,
            _ => 60,
        };
        Capabilities { proxies: true, flattens_cnames: true, marks_records: true, minimum_ttl, maximum_ttl: Some(86_400), ..Capabilities::default() }
    }

    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        observed(async move {
            let zones = native(self, Some(bare(&apex.to_utf8())), "full").await?;
            Ok(zones.into_iter().max_set_by_key(|zone| zone.status.as_deref() == Some("active")))
        })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let name = keys.and_then(|keys| record_names(keys).into_iter().exactly_one().ok()).map(bare_name);
        let request = || Ok(self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_records"])?.query(&[("per_page", Some("5000")), ("name.exact", name.as_deref())]));
        let observe = |row: NativeRecord| {
            let key = RecordKey::from_provider(&apex, &format!("{}.", row.name), &row.kind, PresentationFormat::ZONE)?;
            let value = row.decode(&key);
            let owner = row.comment.as_deref().and_then(Owner::inscribed);
            let native = match &value {
                Ok(_) => json!(row.comment),
                Err(_) => json!({ "comment": row.comment, "type": row.kind, "ttl": row.ttl, "proxied": row.proxied, "fields": row.fields }),
            };
            Ok(Observation { owner, revision: row.modified_on, ..Record::observe(key, Some(row.id), Some(value), native) })
        };
        self.client.list(request).await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let rows = individual_record_changes(changes, held).into_iter().map(|(name, change)| {
            let written = match change {
                EitherOrBoth::Left(row) => ("deletes", json!({ "id": row.identity.id })),
                EitherOrBoth::Right(wanted) => ("posts", body(None, wanted, owner)?),
                EitherOrBoth::Both(row, wanted) => ("patches", body(Some(row), wanted, owner)?),
            };
            Ok((name, written))
        });
        let limit = match zone.observed.plan.as_deref() {
            Some("pro" | "business" | "enterprise") => 3_500,
            _ => 200,
        };
        let requests = batch_by_name(rows.collect::<Result<Vec<_>, DnsError>>()?, |batch, group| batch.len() + group.len() <= limit)?.map(async |batch| {
            let request = self.client.request(Method::POST, ["zones", &zone.identity.id, "dns_records", "batch"])?.json(&batch.into_iter().into_group_map());
            self.client.write::<IgnoredAny>(request).await.map(|_| None)
        });
        submit_changes([requests]).await
    }
}

const fn names(kind: RecordType) -> &'static [&'static str] {
    match kind {
        RecordType::CAA => &["flags", "tag", "value"],
        RecordType::HTTPS | RecordType::SVCB => &["priority", "target", "value"],
        RecordType::MX => &["priority", "content"],
        RecordType::SRV => &["priority", "weight", "port", "target"],
        _ => &["content"],
    }
}

fn body(row: Option<&Observation<Record>>, (set, value): (&RecordSet, &RData), owner: Uuid) -> Result<Value, DnsError> {
    let RecordKey { name, kind } = set.key();
    let fields = encode(value, names(*kind))?.into_iter().map(|(field, held)| match held {
        Value::String(text) if field != "value" => (field, bare(&text).into()),
        held => (field, held),
    });
    let fields = fields.collect::<Map<_, _>>();
    let is_plain = fields.contains_key("content");
    Ok(omit_nulls(json!({
        "id": row.map(|row| &row.identity.id),
        "name": bare_name(name),
        "type": kind,
        "ttl": set.ttl().seconds().unwrap_or(1),
        "proxied": matches!(kind, RecordType::A | RecordType::AAAA | RecordType::CNAME).then_some(set.is_proxied()),
        "comment": row.is_none_or(|row| !row.is_owned_by(owner)).then(|| Owner::inscribe(row.and_then(|row| row.observed.native.as_str()), owner)),
        "content": fields.get("content"),
        "priority": fields.get("priority").filter(|_| is_plain),
        "data": (!is_plain).then_some(&fields),
    })))
}

fn bare(name: &str) -> &str { name.strip_suffix('.').filter(|label| !label.is_empty()).unwrap_or(name) }
