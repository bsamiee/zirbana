use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{TryStreamExt, stream};
use hickory_resolver::proto::rr::rdata::{CNAME, MX, NS, PTR, SRV};
use itertools::Itertools;
use reqwest::{Client, Method, RequestBuilder, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_document::dns::CloudflareZone;

use crate::account::Provider;
use crate::dns::records::{Live, caa, caa_text, exact_rows, failed, parse_value, presentation, record_changes, sequence, supported};
use crate::dns::zones::Located;
use crate::dns::{Authority, ChangeId, Concurrency, Edit, Name, Observation, RData, RecordKey, RecordSet, RecordType, Ttl, Visibility, absolute, observed};
use crate::error::{Call, VendorsError, sdk};
use crate::http::{client, response};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
    result_info: Option<Pagination>,
    #[serde(default)]
    errors: Option<Vec<Problem>>,
}

#[derive(Deserialize)]
pub(crate) struct Pagination {
    total_pages: Option<u64>,
    per_page: Option<NonZero<u64>>,
    total_count: Option<u64>,
}

impl Pagination {
    fn more(&self, page: u64, received: usize) -> bool {
        self.total_pages.map_or_else(|| self.per_page.is_some_and(|size| size.get() <= received as u64 && self.total_count.is_none_or(|total| page < total.div_ceil(size.get()))), |last| received > 0 && page < last)
    }
}

#[derive(Deserialize)]
struct Problem {
    code: Option<u64>,
    message: String,
}

#[derive(Deserialize)]
struct Zone {
    id: String,
    name: String,
    account: Account,
    status: String,
    name_servers: Vec<String>,
    plan: Option<Plan>,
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
pub(super) struct Row {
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
    fn decode(&self, key: &RecordKey) -> Result<RData, VendorsError> {
        let missing = || VendorsError::Missing(key.clone());
        let target = |name: &str| absolute(name).map_err(|source| failed("decode a Cloudflare record target", source));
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

    fn encode(value: &RData) -> Result<Self, VendorsError> {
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

pub(super) struct Driver {
    http: Client,
    token: SecretString,
    zone: String,
    batch_size: usize,
}

// --- [API] -----------------------------------------------------------------------------

fn host(name: &Name) -> String {
    let mut text = name.to_ascii();
    if text.len() > 1 && text.ends_with('.') {
        text.pop();
    }
    text
}

pub(crate) fn endpoint(segments: &[&str]) -> Result<Url, VendorsError> {
    let invalid = sdk(Provider::Cloudflare, "address the DNS API");
    let mut url = Url::parse("https://api.cloudflare.com/client/v4/").map_err(invalid)?;
    url.path_segments_mut().map_err(|()| sdk(Provider::Cloudflare, "form the DNS API path")("expected a DNS API URL"))?.pop_if_empty().extend(segments);
    Ok(url)
}

pub(crate) async fn answer<T: DeserializeOwned>(request: RequestBuilder) -> Result<(T, Option<Pagination>), VendorsError> {
    let (client, request) = request.build_split();
    let request = request.map_err(sdk(Provider::Cloudflare, "build the DNS request"))?;
    let call = Call::request(Provider::Cloudflare, request.url());
    let (status, body) = response(&call, client, request).await?;
    match (status.is_success(), zirbana_document::wire::read::<Envelope<T>>(&body)) {
        (true, Ok(Envelope { success: true, result: Some(value), result_info, .. })) => Ok((value, result_info)),
        (_, Ok(envelope)) => {
            let detail = envelope
                .errors
                .into_iter()
                .flatten()
                .map(|problem| match problem.code {
                    Some(code) => format!("{code}: {}", problem.message),
                    None => problem.message,
                })
                .join(", ");
            Err(VendorsError::Answered { call, status, body: if detail.is_empty() { String::from_utf8_lossy(&body).into_owned() } else { detail } })
        }
        (true, Err(source)) => Err(VendorsError::Undecoded { call, source }),
        (false, Err(_)) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }),
    }
}

pub(crate) async fn list<T: DeserializeOwned>(request: impl Fn(u64) -> RequestBuilder) -> Result<Vec<T>, VendorsError> {
    stream::try_unfold(Some(1_u64), async |page| match page {
        None => Ok::<_, VendorsError>(None),
        Some(page) => {
            let (rows, pagination) = answer::<Vec<T>>(request(page)).await?;
            let next = pagination.filter(|info| info.more(page, rows.len())).and_then(|_| page.checked_add(1));
            Ok(Some((stream::iter(rows.into_iter().map(Ok)), next)))
        }
    })
    .try_flatten()
    .try_collect()
    .await
}

async fn zones(http: &Client, zone: &CloudflareZone, token: &str) -> Result<Vec<Zone>, VendorsError> {
    #[derive(Serialize)]
    struct Query<'zone> {
        name: &'zone str,
        #[serde(rename = "account.id", skip_serializing_if = "Option::is_none")]
        account: Option<&'zone str>,
        page: u64,
    }

    let endpoint = endpoint(&["zones"])?;
    let name = zone.id.domain.as_ref();
    let account = zone.account.as_deref();
    let zones = list::<Zone>(|page| http.get(endpoint.clone()).bearer_auth(token).query(&Query { name, account, page })).await?;
    Ok(zones.into_iter().filter(|candidate| candidate.name.eq_ignore_ascii_case(name) && account.is_none_or(|expected| candidate.account.id == expected)).collect())
}

fn observation(zone: &CloudflareZone, found: &Zone) -> Observation {
    let authority = Authority::Cloudflare { account: found.account.id.clone(), zone: found.id.clone(), status: found.status.clone() };
    observed(&zone.id, authority, Some(Visibility::Public), &found.name_servers)
}

pub(super) async fn open(zone: &CloudflareZone, token: &str) -> Result<(Observation, Driver), VendorsError> {
    let http = client()?;
    let found = zones(&http, zone, token).await?;
    let [found] = <[_; 1]>::try_from(found).map_err(|zones: Vec<Zone>| VendorsError::CloudflareZones { zone: zone.id.clone(), account: zone.account.clone(), count: zones.len() })?;
    let batch_size = match found.plan.as_ref().and_then(|plan| plan.legacy_id.as_deref()) {
        Some("pro" | "business" | "enterprise") => 3_500,
        _ => 200,
    };
    Ok((observation(zone, &found), Driver { http, token: SecretString::from(token.to_owned()), zone: found.id, batch_size }))
}

pub(super) async fn locate(zone: &CloudflareZone, token: &str) -> Result<Option<Located>, VendorsError> {
    match zones(&client()?, zone, token).await?.as_slice() {
        [] => Ok(None),
        [found] => {
            let observation = observation(zone, found);
            let zone = zirbana_document::dns::Zone::Cloudflare(CloudflareZone { account: Some(found.account.id.clone()), ..zone.clone() });
            Ok(Some(Located { zone, observation, operation: None }))
        }
        _ => Err(VendorsError::AmbiguousZone(zone.id.clone())),
    }
}

pub(super) async fn create(zone: &CloudflareZone, token: &str) -> Result<(zirbana_document::dns::Zone, Observation), VendorsError> {
    #[derive(Serialize)]
    struct PublicZone<'record> {
        name: &'record str,
        account: Account,
        #[serde(rename = "type")]
        kind: &'static str,
    }

    let account = zone.account.as_deref().ok_or_else(|| failed("create a Cloudflare DNS zone", "missing account ID"))?;
    let body = PublicZone { name: zone.id.domain.as_ref(), account: Account { id: account.to_owned() }, kind: "full" };
    let request = client()?.post(endpoint(&["zones"])?).bearer_auth(token).json(&body);
    let (found, _) = answer::<Zone>(request).await.map_err(VendorsError::mutation)?;
    super::confirmed(&zone.id, "Cloudflare", &found.name).map_err(VendorsError::unconfirmed)?;
    (found.account.id == account).then_some(()).ok_or_else(|| VendorsError::AuthorityChanged.unconfirmed())?;
    Ok((zirbana_document::dns::Zone::Cloudflare(zone.clone()), observation(zone, &found)))
}

// --- [RECONCILIATION] ------------------------------------------------------------------

impl super::Driver for Driver {
    type Native = Row;
    const CONCURRENCY: Concurrency = Concurrency::ReadBeforeBatch;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Row>>, VendorsError> {
        let endpoint = endpoint(&["zones", &self.zone, "dns_records"])?;
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let rows = futures::future::join_all(names.into_iter().map(async |name| {
            let name = host(name);
            list::<Row>(|page| self.http.get(endpoint.clone()).bearer_auth(self.token.expose_secret()).query(&[("name.exact", name.as_str())]).query(&[("page", page)])).await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| super::records::remote_key(&row.name, &row.kind),
            |row, key| {
                let ttl = match row.ttl {
                    1 => Ttl::Automatic,
                    ttl => Ttl::Seconds(ttl),
                };
                let value = (supported(key.kind) && !matches!(key.kind, RecordType::HTTPS | RecordType::SVCB))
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

    async fn change(&self, edits: &[Edit], live: Vec<Live<Row>>, owner: &str) -> Result<Vec<ChangeId>, VendorsError> {
        let (deletes, added) = record_changes(edits, live);
        let mut groups = BTreeMap::<Name, Batch<'_>>::new();
        for row in deletes {
            groups.entry(row.entry.key.name).or_default().deletes.push(Identity { id: row.native.id });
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
                return Err(failed("fit one Cloudflare DNS name in a change batch", format!("{name} needs {size} changes")));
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
        let endpoint = endpoint(&["zones", &self.zone, "dns_records", "batch"])?;
        sequence(batches, async |chunk| {
            let request = self.http.request(Method::POST, endpoint.clone()).bearer_auth(self.token.expose_secret()).json(&chunk);
            let (result, _) = answer::<Results>(request).await.map_err(VendorsError::mutation)?;
            Ok(result.deletes.into_iter().flatten().chain(result.posts.into_iter().flatten()).map(|record| ChangeId::Cloudflare(record.id)))
        })
        .await
    }
}
