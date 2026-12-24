use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::RecordType;
use itertools::{Either, Itertools};
use reqwest::{Method, StatusCode};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Zone, ZoneProvider, named};
use crate::changes::{Capabilities, Record, RecordChange, Row, batched, observations, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, absolute, is_supported};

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

impl Zones {
    async fn listed(&self, domain: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        let query = [("account.id", self.account.as_deref()), ("name", domain)].into_iter().filter_map(|(field, value)| Some((field, value?))).collect::<Vec<_>>();
        self.client.list(|| Ok(self.client.request(Method::GET, ["zones"])?.query(&query))).await
    }
}

#[async_trait]
impl Scope for Zones {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(self.account.clone()) }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> { stream::once(self.listed(None)).map_ok(|zones| stream::iter(zones.into_iter().map(|zone| Ok(zone.observe())))).try_flatten().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        match self.client.read::<Native>(self.client.request(Method::GET, ["zones", id])?).await {
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            found => found.map(|zone| Some(zone.observe())),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let account = self.account.as_deref().ok_or_else(|| PROVIDER.refuse(domain, "creating a zone needs the account ID"))?;
        let body = json!({ "name": domain, "account": { "id": account }, "type": "full" });
        named(domain, PROVIDER, self.client.write::<Native>(self.client.request(Method::POST, ["zones"])?.json(&body)).await?.observe())
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["zones", &found.identity.id]).await.map(|()| None) }
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: false, proxies: true, marks_records: true, unsupported: &UNSUPPORTED } }

    async fn serving(&self, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
        let serving = self.listed(Some(domain)).await?.into_iter().map(Native::observe).filter(|zone| zone.observed.serves(domain));
        PROVIDER.unique(domain, serving)
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let names = keys.map(|keys| keys.iter().map(|key| bare(&key.name.to_ascii()).to_owned()).collect::<BTreeSet<_>>());
        let filters = names.map_or_else(|| vec![None], |names| names.into_iter().map(Some).collect());
        let listed = filters.iter().map(async |name| {
            let filter = name.iter().map(|name| ("name.exact", name)).collect::<Vec<_>>();
            self.client.list::<NativeRecord>(|| Ok(self.client.request(Method::GET, ["zones", &zone.identity.id, "dns_records"])?.query(&filter))).await
        });
        let rows = join_all(listed).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        observations(
            rows.into_iter().flatten(),
            keys,
            |row| Ok(RecordKey { name: absolute(&row.name)?, kind: row.kind.parse().unwrap_or(RecordType::Unknown(0)) }),
            |row, key| {
                let decode = || {
                    let fields = match (key.kind, &row.data) {
                        (RecordType::CAA | RecordType::SRV, Some(data)) => Fields::deserialize(data).map_err(ProviderError::sdk(PROVIDER, "decode a DNS record"))?,
                        _ => Fields { priority: row.priority, data: row.content.clone(), ..Fields::default() },
                    };
                    let ttl = if row.ttl == 1 { Ttl::Automatic } else { Ttl::Seconds(row.ttl) };
                    let record = RecordSet::new(key.name.clone(), ttl, [fields.decode(PROVIDER, key)?])?;
                    if row.proxied == Some(true) { record.proxied() } else { Ok(record) }
                };
                let value = (is_supported(key.kind) && !UNSUPPORTED.contains(&key.kind)).then(decode).transpose()?;
                Ok(Row { id: Some(row.id.clone()), revision: row.modified_on.clone(), owner: row.comment.as_deref().and_then(marked), value, native: json!(row.comment) })
            },
        )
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

fn bare(name: &str) -> &str { name.strip_suffix('.').filter(|label| !label.is_empty()).unwrap_or(name) }

fn marked(comment: &str) -> Option<Owner> { Owner::among(comment.split_whitespace().filter_map(|word| word.split_once('='))) }

fn comment(held: &[Observation<Record>], key: &RecordKey, owner: Uuid) -> String {
    let note = held.iter().filter(|row| row.observed.key == *key).find_map(|row| row.observed.native.as_str()).unwrap_or_default();
    let words = note.split_whitespace().filter(|word| marked(word).is_none()).map(str::to_owned);
    words.chain([format!("{}={owner}", Owner::KEY)]).join(" ")
}
