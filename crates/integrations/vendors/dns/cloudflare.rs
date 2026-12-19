use futures::{TryStreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_document::CloudflareZone;

use crate::dns::{Authority, LookupError, Observation, observed};
use crate::{Call, VendorsError, client, exchange};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Serialize)]
struct Query<'zone> {
    name: &'zone str,
    #[serde(rename = "account.id", skip_serializing_if = "Option::is_none")]
    account: Option<&'zone str>,
    page: u64,
}

#[derive(Deserialize)]
struct Page {
    success: bool,
    result: Option<Vec<Zone>>,
    result_info: Option<Pagination>,
    #[serde(default)]
    errors: Vec<Problem>,
}

#[derive(Deserialize)]
struct Pagination {
    total_pages: u64,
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

#[derive(Deserialize)]
struct Account {
    id: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(zone: &CloudflareZone, token: &str) -> Result<Observation, LookupError> {
    let client = client()?;
    let call = Call::Cloudflare { path: "/zones".to_owned() };
    let name = zone.id.domain.as_ref();
    let account = zone.account.as_deref();
    let zones = stream::try_unfold(Some(1_u64), async |page| match page {
        None => Ok(None),
        Some(page) => {
            let request = client.get("https://api.cloudflare.com/client/v4/zones").bearer_auth(token).query(&Query { name, account, page });
            let (status, body) = exchange(&call, request).await?;
            match (status.is_success(), zirbana_document::read::<Page>(&body)) {
                (true, Ok(Page { success: true, result: Some(zones), result_info, .. })) => {
                    let next = result_info.and_then(|pagination| (page < pagination.total_pages).then(|| page + 1));
                    let exact = zones.into_iter().filter(|candidate| candidate.name.eq_ignore_ascii_case(name) && account.is_none_or(|expected| candidate.account.id == expected));
                    Ok(Some((exact, next)))
                }
                (_, Ok(answer)) => Err(VendorsError::Answered {
                    call: call.clone(),
                    status,
                    body: answer
                        .errors
                        .into_iter()
                        .map(|problem| match problem.code {
                            Some(code) => format!("{code}: {}", problem.message),
                            None => problem.message,
                        })
                        .join(", "),
                }),
                (true, Err(source)) => Err(VendorsError::Undecoded { call: call.clone(), source }),
                (false, Err(_)) => Err(VendorsError::Answered { call: call.clone(), status, body: String::from_utf8_lossy(&body).into_owned() }),
            }
        }
    })
    .try_fold(Vec::new(), |mut zones, page| {
        zones.extend(page);
        core::future::ready(Ok(zones))
    })
    .await?;
    let [found] = <[_; 1]>::try_from(zones).map_err(|zones: Vec<Zone>| LookupError::CloudflareZones { zone: zone.id.clone(), account: zone.account.clone(), count: zones.len() })?;
    let authority = Authority::Cloudflare { account: found.account.id, zone: found.id, status: found.status };
    Ok(observed(&zone.id, authority, None, found.name_servers))
}
