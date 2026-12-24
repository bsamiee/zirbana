use core::iter;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use hickory_resolver::proto::rr::RecordType;
use itertools::{Either, Itertools};
use reqwest::Method;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Operation, Provider, ProviderError};

use super::{Zone, ZoneProvider, named};
use crate::changes::{Capabilities, ObservedRecord, RecordChange, batched, observations, row_changes, sequence};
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

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: false, proxies: true, marks_records: true, unsupported: &UNSUPPORTED } }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        let account = self.account.as_deref();
        let query = iter::once(("name", domain)).chain(account.map(|id| ("account.id", id))).collect::<Vec<_>>();
        let zones = self.client.list::<Native>(|| Ok(self.client.request(Method::GET, ["zones"])?.query(&query))).await?;
        let mut serving = zones.into_iter().filter(|zone| zone.name.eq_ignore_ascii_case(domain) && account.is_none_or(|expected| zone.account.id == expected));
        match (serving.next(), serving.next()) {
            (found, None) => Ok(found.map(|found| (found.zone(domain), None))),
            (_, Some(_)) => Err(ProviderError::ambiguous(PROVIDER, domain).into()),
        }
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<(Zone, Option<Operation>), DnsError> {
        let account = self.account.as_deref().ok_or_else(|| ProviderError::configuration(PROVIDER, domain, "creating a zone needs the account ID"))?;
        let body = json!({ "name": domain, "account": { "id": account }, "type": "full" });
        let made = self.client.write::<Native>(self.client.request(Method::POST, ["zones"])?.json(&body)).await?;
        named(domain, PROVIDER, &made.name).map_err(ProviderError::unconfirmed)?;
        Ok((made.zone(domain), None))
    }

    async fn records(&self, zone: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
        let names = keys.iter().map(|key| bare(&key.name.to_ascii()).to_owned()).collect::<BTreeSet<_>>();
        let rows = join_all(names.iter().map(async |name| self.client.list::<Row>(|| Ok(self.client.request(Method::GET, ["zones", &zone.id, "dns_records"])?.query(&[("name.exact", name)]))).await))
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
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
                Ok((value, row.comment.clone(), json!({ "id": row.id, "modified": row.modified_on })))
            },
        )
    }

    async fn change(&self, zone: &Zone, changes: &[RecordChange], held: &[ObservedRecord], owner: &str) -> Result<Vec<Operation>, DnsError> {
        let (removed, added) = row_changes(changes, held);
        let retired = removed.into_iter().map(|row| Ok((row.key.name.clone(), Either::Left(json!({ "id": row.native.get("id") })))));
        let wanted = added.into_iter().map(|(set, value)| Fields::encode(value).map(|fields| (set.key().name.clone(), Either::Right(Post::of(set, fields, owner)))));
        let rows = retired.chain(wanted).collect::<Result<Vec<_>, DnsError>>()?;
        let limit = if rows.len() > FREE_BATCH_CHANGES {
            let zone = self.client.read::<Native>(self.client.request(Method::GET, ["zones", &zone.id])?).await?;
            match zone.plan.as_ref().and_then(|plan| plan.legacy_id.as_deref()) {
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
                    let request = self.client.request(Method::POST, ["zones", &zone.id, "dns_records", "batch"])?.json(&json!({ "deletes": deletes, "posts": posts }));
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
    name_servers: Vec<String>,
    plan: Option<Plan>,
}

impl Native {
    fn zone(self, domain: &str) -> Zone { Zone { account: Some(self.account.id), status: Some(self.status), ..Zone::new(domain, Some(PROVIDER), self.id, self.name_servers) } }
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
struct Row {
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
struct Post<'owner> {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    content: Option<String>,
    priority: Option<u16>,
    data: Option<Value>,
    ttl: u32,
    proxied: Option<bool>,
    comment: &'owner str,
}

impl<'owner> Post<'owner> {
    fn of(set: &RecordSet, Fields { priority, weight, port, flags, tag, data }: Fields, comment: &'owner str) -> Self {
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
