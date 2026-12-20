use core::num::NonZero;

use reqwest::Url;
use reqwest::header::HeaderValue;
use rsdo::Client;

use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn account(token: &str) -> Result<Client, VendorsError> {
    HeaderValue::from_str(token).map_err(sdk(Provider::Digitalocean, "read a bearer token"))?;
    Ok(Client::from_token(token))
}

pub(crate) fn team_id(account: &rsdo::types::AccountGetResponseAccount) -> Option<&str> {
    account.team.as_ref()?.uuid.as_deref().filter(|id| !id.is_empty())
}

pub(super) async fn catalog<T>(read: impl AsyncFn(NonZero<u64>, NonZero<u64>) -> Result<(Vec<T>, Option<String>), VendorsError>) -> Result<Vec<T>, VendorsError> {
    let mut rows = Vec::new();
    let mut page = NonZero::<u64>::MIN;
    loop {
        let (items, next) = read(page, const { NonZero::new(200).unwrap() }).await?;
        rows.extend(items);
        let Some(next) = next.filter(|link| !link.is_empty()) else { return Ok(rows) };
        let url = Url::parse(&next).map_err(sdk(Provider::Digitalocean, "decode the page link"))?;
        page = url
            .query_pairs()
            .find(|(key, _)| key == "page")
            .and_then(|(_, value)| value.parse::<NonZero<u64>>().ok())
            .filter(|following| *following > page)
            .ok_or(VendorsError::Pagination { provider: Provider::Digitalocean, endpoint: url })?;
    }
}
