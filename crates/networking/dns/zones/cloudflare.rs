use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::RecordType;
use itertools::{Either, Itertools};
use reqwest::Method;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Zone, ZoneProvider};
use crate::changes::{Capabilities, Record, RecordChange, at_names, batched, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

const UNSUPPORTED: [RecordType; 2] = [RecordType::HTTPS, RecordType::SVCB];

const FREE_BATCH_CHANGES: usize = 200;
const PAID_BATCH_CHANGES: usize = 3_500;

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
    status: String,
    name_servers: Option<Vec<String>>,
    plan: Option<Plan>,
}

impl Native {
    fn observe(self) -> Observation<Zone> {
        let zone = Zone { account: Some(self.account.id), status: Some(self.status), ..Zone::new(&self.name, Some(PROVIDER), self.name_servers.unwrap_or_default()) };
        Observation::new(&self.id, &self.id, None, true, zone)
    }
}

#[derive(Deserialize)]
struct Account {
    id: String,
}

#[derive(Deserialize)]
struct Plan {
    legacy_id: Option<String>,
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
}

impl NativeRecord {
    fn decode(&self, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let fields = match (key.kind, &self.data) {
            (RecordType::CAA | RecordType::SRV, Some(data)) => Fields::deserialize(data).map_err(ProviderError::sdk(PROVIDER, "decode a DNS record"))?,
            _ => Fields { priority: self.priority, data: self.content.clone(), ..Fields::default() },
        };
        let ttl = if self.ttl == 1 { Ttl::Automatic } else { Ttl::Seconds(self.ttl) };
        let record = RecordSet::new(key.name.clone(), ttl, [fields.decode(PROVIDER, key)?])?;
        if self.proxied == Some(true) { record.proxied() } else { Ok(record) }
    }
}

#[skip_serializing_none]
#[derive(Serialize)]
struct Post {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    content: Option<String>,
    priority: Option<u16>,
    data: Option<Value>,
    ttl: u32,
    proxied: Option<bool>,
    comment: String,
}

impl Post {
    fn of(set: &RecordSet, Fields { priority, weight, port, flags, tag, data }: Fields, comment: String) -> Self {
        let RecordKey { name, kind } = set.key();
        let (content, priority, data) = match kind {
            RecordType::CAA => (None, None, Some(json!({ "flags": flags, "tag": tag, "value": data }))),
            RecordType::SRV => (None, None, Some(json!({ "priority": priority, "weight": weight, "port": port, "target": data.as_deref().map(bare) }))),
            _ => (data.as_deref().map(|text| bare(text).to_owned()), priority, None),
        };
        let ttl = match set.ttl() {
            Ttl::Automatic => 1,
            Ttl::Seconds(seconds) => seconds,
        };
        let proxied = matches!(kind, RecordType::A | RecordType::AAAA | RecordType::CNAME).then_some(set.is_proxied());
        Self { name: bare(&name.to_ascii()).to_owned(), kind: (*kind).into(), content, priority, data, ttl, proxied, comment }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> { self.named(None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(self.client.find::<Native>(["zones", id]).await?.map(Native::observe)),
            Lookup::Owner(_) => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Never }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let account = self.account.as_deref().ok_or_else(|| PROVIDER.refuse(domain, "creating a zone needs the account ID"))?;
        let body = json!({ "name": domain, "account": { "id": account }, "type": "full" });
        self.client.write::<Native>(self.client.request(Method::POST, ["zones"])?.json(&body)).await.map(|zone| Submission::new(zone.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["zones", &found.identity.id]).await.map(|()| None) }
}

impl Zones {
    fn named<'zones>(&'zones self, domain: Option<&'zones str>) -> Discovery<'zones, Zone> {
        let listed = async move {
            let query = [("account.id", self.account.as_deref()), ("name", domain)].into_iter().filter_map(|(field, value)| Some((field, value?))).collect::<Vec<_>>();
            let zones = self.client.list::<Native>(|| Ok(self.client.request(Method::GET, ["zones"])?.query(&query))).await?;
            Ok(stream::iter(zones.into_iter().map(|zone| Ok(zone.observe()))))
        };
        stream::once(listed).try_flatten().boxed()
    }
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { proxies: true, marks_records: true, unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { self.named(Some(domain)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let apex = zone.observed.apex()?;
        let rows = at_names(keys, async |name| {
            let filter = name.map(|name| ("name.exact", bare(&name.to_ascii()).to_owned()));
            self.client.list::<NativeRecord>(|| Ok(self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_records"])?.query(filter.as_slice()))).await
        });
        let observe = |row: NativeRecord| {
            let key = RecordKey::within(&apex, &format!("{}.", row.name), &row.kind)?;
            let owner = row.comment.as_deref().and_then(marked);
            Ok(Observation { owner, revision: row.modified_on.clone(), ..Record::observe(key.clone(), Some(row.id.clone()), Some(row.decode(&key)), json!(row.comment)) })
        };
        rows.await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let id = &zone.identity.id;
        let (removed, added) = row_changes(changes, held);
        let retired = removed.into_iter().map(|row| Ok((row.observed.key.name.clone(), Either::Left(json!({ "id": row.identity.id })))));
        let wanted = added.into_iter().map(|(set, value)| Fields::encode(value).map(|fields| (set.key().name.clone(), Either::Right(Post::of(set, fields, comment(held, set.key(), owner))))));
        let rows = retired.chain(wanted).collect::<Result<Vec<_>, DnsError>>()?;
        let limit = if rows.len() > FREE_BATCH_CHANGES {
            let native = self.client.read::<Native>(self.client.request(Method::GET, ["zones", id])?).await?;
            match native.plan.as_ref().and_then(|plan| plan.legacy_id.as_deref()) {
                Some("pro" | "business" | "enterprise") => PAID_BATCH_CHANGES,
                _ => FREE_BATCH_CHANGES,
            }
        } else {
            FREE_BATCH_CHANGES
        };
        sequence(
            batched(rows, move |batch, group| batch.len() + group.len() <= limit)?
                .map(async |batch| {
                    let (deletes, posts): (Vec<_>, Vec<_>) = batch.into_iter().partition_map(|row| row);
                    let request = self.client.request(Method::POST, ["zones", id, "dns_records", "batch"])?.json(&json!({ "deletes": deletes, "posts": posts }));
                    Ok(self.client.write::<IgnoredAny>(request).await.map(|_| None)?)
                })
                .collect(),
        )
        .await
    }
}

fn bare(name: &str) -> &str { name.strip_suffix('.').filter(|label| !label.is_empty()).unwrap_or(name) }

fn marked(comment: &str) -> Option<Owner> { Owner::among(comment.split_whitespace().filter_map(|word| word.split_once('='))) }

fn comment(held: &[Observation<Record>], key: &RecordKey, owner: Uuid) -> String {
    let note = held.iter().filter(|row| row.observed.key == *key).find_map(|row| row.observed.native.as_str()).unwrap_or_default();
    let words = note.split_whitespace().filter(|word| marked(word).is_none()).map(str::to_owned);
    words.chain([format!("{}={owner}", Owner::KEY)]).join(" ")
}
