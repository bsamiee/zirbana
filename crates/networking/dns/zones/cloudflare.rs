use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use hickory_resolver::proto::rr::rdata::{CNAME, MX, NS, PTR, SRV};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{CreatedZone, FoundZone, Visibility, Zone, ZoneIdentity, ZoneProvider, named, other_zone};
use crate::changes::{Capabilities, ChangeId, Concurrency, ProviderRecord, RecordChange, RecordProvider, exact_rows, record_changes, remote_key, sequence};
use crate::errors::DnsError;
use crate::records::presentation::{caa, caa_text, parse_value, presentation};
use crate::records::{RecordKey, RecordSet, Ttl, absolute, supported};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    client: Client,
    account: Option<String>,
}

impl Zones {
    #[must_use]
    pub const fn new(client: Client, account: Option<String>) -> Self { Self { client, account } }

    async fn find(&self, domain: &str) -> Result<Option<RemoteZone>, DnsError> {
        #[derive(Serialize)]
        struct Query<'zone> {
            name: &'zone str,
            #[serde(rename = "account.id", skip_serializing_if = "Option::is_none")]
            account: Option<&'zone str>,
            page: u64,
        }

        let account = self.account.as_deref();
        let zones = self.client.list::<RemoteZone>(|page| Ok(self.client.request(Method::GET, ["zones"])?.query(&Query { name: domain, account, page }))).await?;
        let mut serving = zones.into_iter().filter(|zone| zone.name.eq_ignore_ascii_case(domain) && account.is_none_or(|expected| zone.account.id == expected));
        match (serving.next(), serving.next()) {
            (found, None) => Ok(found),
            (_, Some(_)) => Err(ProviderError::ambiguous(PROVIDER, domain).into()),
        }
    }
}

impl ZoneProvider for Zones {
    type Records = Records;

    async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError> { self.find(domain).await.map(|found| found.map(|found| FoundZone { zone: found.zone(domain), request: None })) }

    async fn create(&self, domain: &str, _: Uuid) -> Result<CreatedZone, DnsError> {
        #[derive(Serialize)]
        struct PublicZone<'record> {
            name: &'record str,
            account: Account,
            #[serde(rename = "type")]
            kind: &'static str,
        }

        let account = self.account.as_deref().ok_or_else(|| ProviderError::configuration(PROVIDER, domain, "creating a zone needs the account ID"))?;
        let body = PublicZone { name: domain, account: Account { id: account.to_owned() }, kind: "full" };
        let found = self.client.write::<RemoteZone>(self.client.request(Method::POST, ["zones"])?.json(&body)).await?;
        let unconfirmed = |source: DnsError| ProviderError::sdk(PROVIDER, "identify the new Cloudflare zone")(source).unconfirmed();
        named(domain, PROVIDER, &found.name).map_err(unconfirmed)?;
        (found.account.id == account).ok_or_else(|| unconfirmed(other_zone(PROVIDER, account, &found.account.id)))?;
        Ok(CreatedZone { zone: found.zone(domain), change: None })
    }

    async fn open(&self, domain: &str) -> Result<(Zone, Records), DnsError> {
        let found = self.find(domain).await?.ok_or_else(|| DnsError::MissingZone(domain.to_owned()))?;
        let batch_size = match found.plan.as_ref().and_then(|plan| plan.legacy_id.as_deref()) {
            Some("pro" | "business" | "enterprise") => 3_500,
            _ => 200,
        };
        Ok((found.zone(domain), Records { client: self.client.clone(), zone: found.id, batch_size }))
    }
}

pub(crate) struct Records {
    client: Client,
    zone: String,
    batch_size: usize,
}

impl RecordProvider for Records {
    type Native = Row;
    const CAPABILITIES: Capabilities = Capabilities { concurrency: Concurrency::ReadBeforeBatch, proxies: true, marks_records: true, unsupported: &[RecordType::HTTPS, RecordType::SVCB] };

    async fn list(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ProviderRecord<Row>>, DnsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let rows = join_all(names.into_iter().map(async |name| {
            let name = host(name);
            self.client.list::<Row>(|page| Ok(self.client.request(Method::GET, ["zones", &self.zone, "dns_records"])?.query(&[("name.exact", name.as_str())]).query(&[("page", page)]))).await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| remote_key(&row.name, &row.kind),
            |row, key| {
                let ttl = match row.ttl {
                    1 => Ttl::Automatic,
                    ttl => Ttl::Seconds(ttl),
                };
                let value = (supported(key.kind) && !Self::CAPABILITIES.unsupported.contains(&key.kind))
                    .then(|| {
                        let record = RecordSet::new(key.name.clone(), ttl, [row.data.decode(key)?])?;
                        match row.proxied {
                            Some(true) => record.proxied(),
                            _ => Ok(record),
                        }
                    })
                    .transpose()?;
                let revision = Some(format!("{}/{}", row.id, row.modified_on.as_deref().unwrap_or_default()));
                Ok((value, row.comment.clone(), revision))
            },
        )
    }

    async fn change(&self, changes: &[RecordChange], held: Vec<ProviderRecord<Row>>, owner: &str) -> Result<Vec<ChangeId>, DnsError> {
        let (deletes, added) = record_changes(changes, held);
        let mut groups = BTreeMap::<Name, Batch<'_>>::new();
        for row in deletes {
            groups.entry(row.observed.key.name).or_default().deletes.push(Identity { id: row.native.id });
        }
        for (set, value) in added {
            let row = Post {
                name: host(&set.key().name),
                kind: set.key().kind.into(),
                data: RecordData::encode(value)?,
                ttl: match set.ttl() {
                    Ttl::Automatic => 1,
                    Ttl::Seconds(seconds) => seconds,
                },
                proxied: matches!(set.key().kind, RecordType::A | RecordType::AAAA | RecordType::CNAME).then_some(set.is_proxied()),
                comment: owner,
            };
            groups.entry(set.key().name.clone()).or_default().posts.push(row);
        }
        let mut batches = Vec::new();
        let mut batch = Batch::default();
        for (name, group) in groups {
            let size = group.deletes.len() + group.posts.len();
            if size > self.batch_size {
                return Err(ProviderError::sdk(PROVIDER, "fit one Cloudflare DNS name in a change batch")(format!("{name} needs {size} changes")).into());
            }
            if size + batch.deletes.len() + batch.posts.len() > self.batch_size {
                batches.push(core::mem::take(&mut batch));
            }
            batch.deletes.extend(group.deletes);
            batch.posts.extend(group.posts);
        }
        if !batch.deletes.is_empty() || !batch.posts.is_empty() {
            batches.push(batch);
        }
        sequence(batches, async |chunk| {
            let request = self.client.request(Method::POST, ["zones", &self.zone, "dns_records", "batch"])?.json(&chunk);
            let result = self.client.write::<Results>(request).await?;
            Ok(result.deletes.into_iter().flatten().chain(result.posts.into_iter().flatten()).map(|record| ChangeId::Cloudflare(record.id)))
        })
        .await
    }
}

#[derive(Deserialize)]
struct RemoteZone {
    id: String,
    name: String,
    account: Account,
    status: String,
    name_servers: Vec<String>,
    plan: Option<Plan>,
}

impl RemoteZone {
    fn zone(&self, domain: &str) -> Zone {
        let identity = ZoneIdentity::Cloudflare { account: self.account.id.clone(), zone: self.id.clone(), status: self.status.clone() };
        Zone::new(domain, identity, Some(Visibility::Public), &self.name_servers)
    }
}

#[derive(Deserialize)]
struct Plan {
    legacy_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Account {
    id: String,
}

#[derive(Deserialize)]
pub(crate) struct Row {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    data: RecordData,
    ttl: u32,
    proxied: Option<bool>,
    comment: Option<String>,
    modified_on: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct RecordData {
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Structured>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Structured {
    Caa { flags: u8, tag: String, value: String },
    Srv { priority: u16, weight: u16, port: u16, target: String },
    Other(serde_json::Value),
}

impl RecordData {
    fn decode(&self, key: &RecordKey) -> Result<RData, DnsError> {
        let missing = || DnsError::Incomplete(key.clone());
        let target = |name: &str| absolute(name).map_err(ProviderError::sdk(PROVIDER, "decode a Cloudflare record target"));
        match (&self.data, key.kind) {
            (Some(Structured::Caa { flags, tag, value }), RecordType::CAA) => caa(*flags, tag, value),
            (Some(Structured::Srv { priority, weight, port, target: host }), RecordType::SRV) => Ok(RData::SRV(SRV::new(*priority, *weight, *port, target(host)?))),
            (_, RecordType::MX) => {
                let content = self.content.as_deref().ok_or_else(missing)?;
                match self.priority {
                    Some(priority) => Ok(RData::MX(MX::new(priority, target(content)?))),
                    None => parse_value(key, content, true),
                }
            }
            _ => parse_value(key, self.content.as_deref().ok_or_else(missing)?, true),
        }
    }

    fn encode(value: &RData) -> Result<Self, DnsError> {
        match value {
            RData::CAA(record) => {
                let (flags, tag, payload) = caa_text(record)?;
                Ok(Self { data: Some(Structured::Caa { flags, tag: tag.to_owned(), value: payload.to_owned() }), ..Self::default() })
            }
            RData::MX(record) => Ok(Self { content: Some(host(&record.exchange)), priority: Some(record.preference), ..Self::default() }),
            RData::SRV(record) => Ok(Self { data: Some(Structured::Srv { priority: record.priority, weight: record.weight, port: record.port, target: host(&record.target) }), ..Self::default() }),
            RData::CNAME(CNAME(target)) | RData::NS(NS(target)) | RData::PTR(PTR(target)) => Ok(Self { content: Some(host(target)), ..Self::default() }),
            value => Ok(Self { content: Some(presentation(value)), ..Self::default() }),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Identity {
    id: String,
}

#[derive(Serialize)]
struct Post<'owner> {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    data: RecordData,
    ttl: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxied: Option<bool>,
    comment: &'owner str,
}

#[derive(Default, Serialize)]
struct Batch<'owner> {
    deletes: Vec<Identity>,
    posts: Vec<Post<'owner>>,
}

#[derive(Deserialize)]
struct Results {
    #[serde(default)]
    deletes: Option<Vec<Identity>>,
    #[serde(default)]
    posts: Option<Vec<Identity>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn host(name: &Name) -> String {
    let mut text = name.to_ascii();
    if text.len() > 1 && text.ends_with('.') {
        text.pop();
    }
    text
}
