use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::http::stated;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, bare_name, unused};
use crate::changes::{Capabilities, Record, RecordChange, batched, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::{decode, encode};
use crate::records::presentation::TextForm;
use crate::records::{RecordKey, RecordSet, Ttl, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const BATCH_CHANGES: usize = 200;
const PAGE_RECORDS: &str = "5000";
const QUERY_NAMES: usize = 50;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    pub client: Client,
    pub account: Option<String>,
}

#[async_trait]
impl Scope for Zones {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> {
        match &self.account {
            Some(stated) => Ok(Some(stated.clone())),
            None => Ok(self.client.accounts().await?.into_iter().exactly_one().ok().map(|account| account.id.simple().to_string())),
        }
    }

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> { Ok(self.client.accounts().await?.into_iter().any(|reached| reached.id.simple().to_string() == account)) }
}

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    account: Account,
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
        let zone = Zone::new(&bare_name(PROVIDER, &self.name)?, Some(PROVIDER), [self.name_servers, self.vanity_name_servers].into_iter().flatten().flatten());
        Ok(Observation::new(&self.id, &self.id, None, is_served, Zone { account: Some(self.account.id), status: self.status, visibility: Some(visibility), ..zone }))
    }
}

#[derive(Deserialize)]
struct Account {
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
    fields: Map<String, Value>,
}

impl NativeRecord {
    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let is_managed = self.fields.get("meta").and_then(|meta| meta.get("read_only")).and_then(Value::as_bool).unwrap_or_default();
        (!is_managed).ok_or_else(|| DnsError::refused(key, "another Cloudflare product manages it"))?;
        let fields = self.fields.get("data").and_then(Value::as_object).filter(|_| is_structured(names(key.kind))).unwrap_or(&self.fields);
        let ttl = if self.ttl == 1 { Ttl::Automatic } else { Ttl::Seconds(self.ttl) };
        let record = RecordSet::new(key.name.clone(), ttl, [decode(PROVIDER, key, names(key.kind), fields)?])?;
        if self.proxied == Some(true) { record.proxied() } else { Ok(record) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> { observed(self.native(None, "full,partial,secondary,internal")) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let found = self.client.find::<Native>(["zones", id]).await?;
        let is_selected = found.iter().all(|zone| self.account.as_ref().is_none_or(|account| *account == zone.account.id));
        is_selected.ok_or_else(|| PROVIDER.refuse(id, "it belongs to another account than the selected one"))?;
        found.map(Native::observe).transpose()
    }

    fn replay(&self) -> Replay { Replay::Never }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let account = self.account.as_deref().ok_or_else(|| PROVIDER.refuse(domain, "creating a zone needs the account ID"))?;
        let body = json!({ "name": bare_name(PROVIDER, domain)?, "account": { "id": account }, "type": "full" });
        self.client.write::<Native>(self.client.request(Method::POST, ["zones"])?.json(&body)).await.map(|zone| Submission::new(zone.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, found).await?;
        self.client.delete(["zones", &found.identity.id]).await.map(|()| None)
    }
}

impl Zones {
    async fn native(&self, name: Option<&str>, setups: &str) -> Result<Vec<Native>, ProviderError> {
        let query = [("account.id", self.account.as_deref()), ("name", name), ("type", Some(setups)), ("per_page", Some("50"))];
        self.client.list(|| Ok(self.client.request(Method::GET, ["zones"])?.query(&query))).await
    }
}

fn observed<'zones>(zones: impl Future<Output = Result<Vec<Native>, ProviderError>> + Send + 'zones) -> Discovery<'zones, Zone> {
    stream::once(zones).map_ok(|zones| stream::iter(zones.into_iter().map(Native::observe))).try_flatten().boxed()
}

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { proxies: true, marks_records: true, minimum_ttl: 30, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> {
        observed(async move {
            let name = absolute(domain).map_or_else(|_| domain.to_owned(), |name| name.to_utf8());
            let zones = self.native(Some(bare(&name)), "full").await?;
            Ok(zones.into_iter().max_set_by_key(|zone| zone.status.as_deref() == Some("active")))
        })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let names = keys.map(|keys| keys.iter().map(|key| &key.name).dedup().collect_vec()).filter(|names| names.len() <= QUERY_NAMES).unwrap_or_default();
        let any = (!names.is_empty()).then(|| ("match", "any".to_owned()));
        let filter = names.into_iter().map(|name| ("name", bare(&TextForm::ZONE.name(name)).to_owned())).chain(any).collect_vec();
        let request = || Ok(self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_records"])?.query(&[("per_page", PAGE_RECORDS)]).query(&filter));
        let observe = |row: NativeRecord| {
            let key = RecordKey::within(&apex, &format!("{}.", row.name), &row.kind, TextForm::ZONE)?;
            let value = row.decode(&key);
            let owner = row.comment.as_deref().and_then(Owner::inscribed);
            Ok(Observation { owner, revision: row.modified_on, ..Record::observe(key, Some(row.id), Some(value), json!(row.comment)) })
        };
        self.client.list(request).await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let rows = row_changes(changes, held).into_iter().map(|change| match change {
            EitherOrBoth::Left(row) => Ok((row.observed.key.name.clone(), ("deletes", json!({ "id": row.identity.id })))),
            EitherOrBoth::Right((set, value)) => Ok((set.key().name.clone(), ("posts", body(None, set, value, Some(&Owner::inscribe(None, owner)))?))),
            EitherOrBoth::Both(row, (set, value)) => {
                let comment = (!row.is_owned_by(owner)).then(|| Owner::inscribe(row.observed.native.as_str(), owner));
                Ok((set.key().name.clone(), ("patches", body(Some(&row.identity.id), set, value, comment.as_deref())?)))
            }
        });
        let requests = batched(rows.collect::<Result<Vec<_>, DnsError>>()?, |batch, group| batch.len() + group.len() <= BATCH_CHANGES).map(async |batch| {
            let request = self.client.request(Method::POST, ["zones", &zone.identity.id, "dns_records", "batch"])?.json(&batch.into_iter().into_group_map());
            self.client.write::<IgnoredAny>(request).await.map(|_| None)
        });
        sequence(vec![requests.collect()]).await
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

fn is_structured(names: &[&str]) -> bool { !names.contains(&"content") }

fn body(id: Option<&str>, set: &RecordSet, value: &RData, comment: Option<&str>) -> Result<Value, DnsError> {
    let (RecordKey { name, kind }, names) = (set.key(), names(set.key().kind));
    let fields = encode(value, names)?.into_iter().map(|(field, held)| match held {
        Value::String(text) if field != "value" => (field, bare(&text).into()),
        held => (field, held),
    });
    let fields = fields.collect::<Map<_, _>>();
    let ttl = if let Ttl::Seconds(seconds) = set.ttl() { seconds } else { 1 };
    let proxied = matches!(kind, RecordType::A | RecordType::AAAA | RecordType::CNAME).then_some(set.is_proxied());
    let common = json!({ "id": id, "name": bare(&TextForm::ZONE.name(name)), "type": kind, "ttl": ttl, "proxied": proxied, "comment": comment });
    let stated_by = if is_structured(names) { json!({ "data": fields }) } else { fields.into() };
    Ok(stated([common, stated_by].into_iter().filter_map(|part| if let Value::Object(held) = part { Some(held) } else { None }).flatten().collect()))
}

fn bare(name: &str) -> &str { name.strip_suffix('.').filter(|label| !label.is_empty()).unwrap_or(name) }
