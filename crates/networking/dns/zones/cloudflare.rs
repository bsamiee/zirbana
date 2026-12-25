use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::http::stated;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, unused};
use crate::changes::{Capabilities, Record, RecordChange, batched, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::presentation::TextForm;
use crate::records::{RecordKey, RecordSet, Ttl, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const BATCH_CHANGES: usize = 200;
const PAGE_RECORDS: u32 = 5_000;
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

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(self.account.clone()) }
}

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    account: Account,
    #[serde(rename = "type", default)]
    setup: Setup,
    status: Option<String>,
    name_servers: Option<Vec<String>>,
    vanity_name_servers: Option<Vec<String>>,
}

impl Native {
    fn observe(self) -> Result<Observation<Zone>, ProviderError> {
        let visibility = match self.setup {
            Setup::Full | Setup::Secondary => Visibility::Public,
            Setup::Partial | Setup::Internal => Visibility::Private,
        };
        let is_served = self.status.as_deref() != Some("initializing");
        let name_servers = [self.name_servers, self.vanity_name_servers].into_iter().flatten().flatten();
        let zone = Zone::new(&TextForm::Zone.name(&zone_name(&self.name)?), Some(PROVIDER), name_servers);
        Ok(Observation::new(&self.id, &self.id, None, is_served, Zone { account: Some(self.account.id), status: self.status, visibility: Some(visibility), ..zone }))
    }
}

#[derive(Deserialize)]
struct Account {
    id: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Setup {
    #[default]
    Full,
    Partial,
    Secondary,
    Internal,
}

#[derive(Deserialize)]
struct NativeRecord {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: Option<String>,
    priority: Option<u16>,
    data: Option<Value>,
    ttl: u32,
    proxied: Option<bool>,
    comment: Option<String>,
    modified_on: Option<String>,
    meta: Option<Meta>,
}

impl NativeRecord {
    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let is_managed = self.meta.as_ref().is_some_and(|meta| meta.read_only);
        (!is_managed).ok_or_else(|| DnsError::refused(key, "another Cloudflare product manages it"))?;
        let fields = match (key.kind, &self.data) {
            (RecordType::CAA | RecordType::HTTPS | RecordType::SRV | RecordType::SVCB, Some(data)) => Fields::deserialize(data).map_err(ProviderError::sdk(PROVIDER, "decode a DNS record"))?,
            _ => Fields { priority: self.priority, data: self.content.clone(), ..Fields::default() },
        };
        let ttl = if self.ttl == 1 { Ttl::Automatic } else { Ttl::Seconds(self.ttl) };
        let record = RecordSet::new(key.name.clone(), ttl, [fields.decode(PROVIDER, key)?])?;
        if self.proxied == Some(true) { record.proxied() } else { Ok(record) }
    }
}

#[derive(Deserialize)]
struct Meta {
    #[serde(default)]
    read_only: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> { observed(self.native(None, "full,partial,secondary,internal")) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        let selected = |zone: Native| {
            let is_selected = self.account.as_ref().is_none_or(|account| *account == zone.account.id);
            is_selected.ok_or_else(|| PROVIDER.refuse(id, "it belongs to another account than the selected one"))?;
            zone.observe()
        };
        self.client.find(["zones", id]).await?.map(selected).transpose()
    }

    fn replay(&self) -> Replay { Replay::Never }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let account = self.account.as_deref().ok_or_else(|| PROVIDER.refuse(domain, "creating a zone needs the account ID"))?;
        let name = TextForm::Bare.name(&zone_name(domain)?);
        let body = json!({ "name": bare(&name), "account": { "id": account }, "type": "full" });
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

fn zone_name(domain: &str) -> Result<Name, ProviderError> { absolute(domain).map_err(ProviderError::sdk(PROVIDER, "read the domain")) }

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { proxies: true, marks_records: true, minimum_ttl: 30, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> {
        observed(async move {
            let name = zone_name(domain)?.to_utf8();
            let zones = self.native(Some(bare(&name)), "full").await?;
            Ok(zones.into_iter().max_set_by_key(|zone| zone.status.as_deref() == Some("active")))
        })
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let filters = match keys {
            None => vec![Vec::new()],
            Some(keys) => {
                let names = keys.iter().map(|key| &key.name).dedup().map(|name| ("name", bare(&TextForm::Bare.name(name)).to_owned())).collect_vec();
                names.chunks(QUERY_NAMES).map(|names| names.iter().cloned().chain([("match", "any".to_owned())]).collect_vec()).collect_vec()
            }
        };
        let listed = join_all(filters.iter().map(async |filter| {
            let request = || Ok(self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_records"])?.query(&[("per_page", PAGE_RECORDS)]).query(filter));
            self.client.list::<NativeRecord>(request).await
        }));
        let observe = |row: NativeRecord| {
            let key = RecordKey::within(&apex, &format!("{}.", row.name), &row.kind, TextForm::Bare)?;
            let value = row.decode(&key);
            let owner = row.comment.as_deref().and_then(Owner::inscribed);
            Ok(Observation { owner, revision: row.modified_on, ..Record::observe(key, Some(row.id), Some(value), json!(row.comment)) })
        };
        listed.await.into_iter().flatten_ok().map(|row| observe(row?)).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let rows = row_changes(changes, held).into_iter().map(|(key, change)| {
            let entry = match change {
                EitherOrBoth::Left(row) => ("deletes", json!({ "id": row.identity.id })),
                EitherOrBoth::Right((set, value)) => ("posts", body(None, set, value, Some(&Owner::inscribe(None, owner)))?),
                EitherOrBoth::Both(row, (set, value)) => {
                    let comment = (!row.is_owned_by(owner)).then(|| Owner::inscribe(row.observed.native.as_str(), owner));
                    ("patches", body(Some(&row.identity.id), set, value, comment.as_deref())?)
                }
            };
            Ok((key.name.clone(), entry))
        });
        let batches = batched(rows.collect::<Result<Vec<_>, DnsError>>()?, |batch, group| batch.len() + group.len() <= BATCH_CHANGES)?;
        let requests = batches.map(async |batch| {
            let request = self.client.request(Method::POST, ["zones", &zone.identity.id, "dns_records", "batch"])?.json(&batch.into_iter().into_group_map());
            Ok(self.client.write::<IgnoredAny>(request).await.map(|_| None)?)
        });
        sequence(requests.collect()).await
    }
}

fn body(id: Option<&str>, set: &RecordSet, value: &RData, comment: Option<&str>) -> Result<Value, DnsError> {
    let RecordKey { name, kind } = set.key();
    let Fields { priority, weight, port, flags, tag, data, value } = Fields::encode(value)?;
    let target = data.as_deref().map(bare);
    let (content, order, parts) = match kind {
        RecordType::CAA => (None, None, json!({ "flags": flags, "tag": tag, "value": data })),
        RecordType::HTTPS | RecordType::SVCB => (None, None, json!({ "priority": priority, "target": target, "value": value })),
        RecordType::SRV => (None, None, json!({ "priority": priority, "weight": weight, "port": port, "target": target })),
        _ => (target, priority, Value::Null),
    };
    let ttl = if let Ttl::Seconds(seconds) = set.ttl() { seconds } else { 1 };
    let proxied = matches!(kind, RecordType::A | RecordType::AAAA | RecordType::CNAME).then_some(set.is_proxied());
    let name = TextForm::Bare.name(name);
    Ok(stated(json!({ "id": id, "name": bare(&name), "type": kind, "content": content, "priority": order, "data": parts, "ttl": ttl, "proxied": proxied, "comment": comment })))
}

fn bare(name: &str) -> &str { name.strip_suffix('.').filter(|label| !label.is_empty()).unwrap_or(name) }
