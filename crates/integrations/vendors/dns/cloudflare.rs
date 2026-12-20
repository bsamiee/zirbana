use std::collections::BTreeSet;
use std::num::NonZeroU64;

use futures::{TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Client, Method, RequestBuilder, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_document::dns::CloudflareZone;

use crate::dns::records::{Live, exact_rows, failed, presentation, read_set, record_changes, supported};
use crate::dns::zones::Located;
use crate::dns::{Authority, ChangeId, Concurrency, Edit, LookupError, Observation, RecordError, RecordKey, RecordType, Ttl, Visibility, observed};
use crate::account::Provider;
use crate::error::{Call, VendorsError, sdk};
use crate::http::{client, response};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
    result_info: Option<Pagination>,
    #[serde(default)]
    errors: Vec<Problem>,
}

#[derive(Deserialize)]
pub(super) struct Pagination {
    total_pages: Option<u64>,
    per_page: Option<NonZeroU64>,
    total_count: Option<u64>,
}

impl Pagination {
    fn more(&self, page: u64, received: usize) -> bool {
        self.total_pages.map_or_else(|| self.per_page.is_some_and(|size| size.get() <= received as u64 && self.total_count.is_none_or(|total| page < total.div_ceil(size.get()))), |last| page < last)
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
    content: String,
    ttl: u32,
    proxied: Option<bool>,
    comment: Option<String>,
    modified_on: Option<String>,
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
    content: String,
    ttl: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxied: Option<bool>,
    comment: &'owner str,
}

#[derive(Serialize)]
struct Batch<'owner> {
    deletes: Vec<Identity>,
    posts: Vec<Post<'owner>>,
}

#[derive(Deserialize)]
struct Results {
    #[serde(default)]
    deletes: Vec<Identity>,
    #[serde(default)]
    posts: Vec<Identity>,
}

pub(super) struct Driver<'token> {
    http: Client,
    token: &'token str,
    zone: String,
}

// --- [API] -----------------------------------------------------------------------------

pub(super) fn endpoint(segments: &[&str]) -> Result<Url, VendorsError> {
    let invalid = sdk(Provider::Cloudflare, "address the DNS API");
    let mut url = Url::parse("https://api.cloudflare.com/client/v4/").map_err(invalid)?;
    url.path_segments_mut().map_err(|()| sdk(Provider::Cloudflare, "form the DNS API path")("expected a DNS API URL"))?.pop_if_empty().extend(segments);
    Ok(url)
}

pub(super) async fn answer<T: DeserializeOwned>(request: RequestBuilder) -> Result<(T, Option<Pagination>), VendorsError> {
    let (client, request) = request.build_split();
    let request = request.map_err(sdk(Provider::Cloudflare, "build the DNS request"))?;
    let call = Call::request(Provider::Cloudflare, request.url());
    let (status, body) = response(&call, client, request).await?;
    match (status.is_success(), zirbana_document::wire::read::<Envelope<T>>(&body)) {
        (true, Ok(Envelope { success: true, result: Some(value), result_info, .. })) => Ok((value, result_info)),
        (_, Ok(envelope)) => Err(VendorsError::Answered {
            call,
            status,
            body: envelope
                .errors
                .into_iter()
                .map(|problem| match problem.code {
                    Some(code) => format!("{code}: {}", problem.message),
                    None => problem.message,
                })
                .join(", "),
        }),
        (true, Err(source)) => Err(VendorsError::Undecoded { call, source }),
        (false, Err(_)) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }),
    }
}

pub(super) async fn list<T: DeserializeOwned>(request: impl Fn(u64) -> RequestBuilder) -> Result<Vec<T>, VendorsError> {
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

pub(super) async fn open<'token>(zone: &CloudflareZone, token: &'token str) -> Result<(Observation, Driver<'token>), LookupError> {
    let http = client()?;
    let found = zones(&http, zone, token).await?;
    let [found] = <[_; 1]>::try_from(found).map_err(|zones: Vec<Zone>| LookupError::CloudflareZones { zone: zone.id.clone(), account: zone.account.clone(), count: zones.len() })?;
    Ok((observation(zone, &found), Driver { http, token, zone: found.id }))
}

pub(super) async fn locate(zone: &CloudflareZone, token: &str) -> Result<Option<Located>, RecordError> {
    match zones(&client()?, zone, token).await?.as_slice() {
        [] => Ok(None),
        [found] => {
            let observation = observation(zone, found);
            let zone = zirbana_document::dns::Zone::Cloudflare(CloudflareZone { account: Some(found.account.id.clone()), ..zone.clone() });
            Ok(Some(Located { zone, observation, operation: None }))
        }
        _ => Err(RecordError::AmbiguousZone(zone.id.clone())),
    }
}

pub(super) async fn create(zone: &CloudflareZone, token: &str) -> Result<(zirbana_document::dns::Zone, Observation), RecordError> {
    #[derive(Serialize)]
    struct PublicZone<'a> {
        name: &'a str,
        account: Account,
        #[serde(rename = "type")]
        kind: &'static str,
    }

    let account = zone.account.as_deref().ok_or_else(|| failed("create a Cloudflare DNS zone", "missing account ID"))?;
    let body = PublicZone { name: zone.id.domain.as_ref(), account: Account { id: account.to_owned() }, kind: "full" };
    let request = client()?.post(endpoint(&["zones"])?).bearer_auth(token).json(&body);
    let (found, _) = answer::<Zone>(request).await?;
    super::confirmed(&zone.id, "Cloudflare", &found.name)?;
    (found.account.id == account).then_some(()).ok_or(RecordError::AuthorityChanged)?;
    Ok((zirbana_document::dns::Zone::Cloudflare(zone.clone()), observation(zone, &found)))
}

// --- [RECONCILIATION] ------------------------------------------------------------------

impl super::Driver for Driver<'_> {
    type Native = Row;
    const CONCURRENCY: Concurrency = Concurrency::ReadBeforeBatch;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Row>>, RecordError> {
        let endpoint = endpoint(&["zones", &self.zone, "dns_records"])?;
        let names: BTreeSet<_> = keys.iter().map(|key| &key.name).collect();
        let rows = futures::future::try_join_all(names.into_iter().map(async |name| {
            let name = name.to_ascii();
            list::<Row>(|page| self.http.get(endpoint.clone()).bearer_auth(self.token).query(&[("name.exact", name.trim_end_matches('.'))]).query(&[("page", page)])).await
        }))
        .await?;
        exact_rows(
            rows.into_iter().flatten(),
            keys,
            |row| super::records::remote_key(&row.name, &row.kind),
            |row, key| {
                let ttl = match row.ttl {
                    1 => Ttl::Automatic,
                    ttl => Ttl::Seconds(ttl),
                };
                let value = supported(key.kind).then(|| read_set(key, ttl, row.proxied.unwrap_or_default(), [row.content.as_str()], true)).transpose()?;
                let revision = Some(format!("{}/{}", row.id, row.modified_on.as_deref().unwrap_or_default()));
                Ok((value, row.comment.clone(), revision))
            },
        )
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Row>>, owner: &str) -> Result<Vec<ChangeId>, RecordError> {
        let (deletes, added) = record_changes(edits, live);
        let deletes = deletes.into_iter().map(|row| Identity { id: row.native.id }).collect();
        let posts = added
            .into_iter()
            .map(|(set, value)| Post {
                name: set.key().name.to_ascii(),
                kind: set.key().kind.into(),
                content: presentation(value),
                ttl: match set.ttl() {
                    Ttl::Automatic => 1,
                    Ttl::Seconds(seconds) => seconds,
                },
                proxied: (set.key().kind != RecordType::TXT).then_some(set.is_proxied()),
                comment: owner,
            })
            .collect();
        let endpoint = endpoint(&["zones", &self.zone, "dns_records", "batch"])?;
        let request = self.http.request(Method::POST, endpoint).bearer_auth(self.token).json(&Batch { deletes, posts });
        let (result, _) = answer::<Results>(request).await?;
        Ok(result.deletes.into_iter().chain(result.posts).map(|record| ChangeId::Cloudflare(record.id)).collect())
    }
}
