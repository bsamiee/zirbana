use std::collections::{BTreeSet, HashSet};

use bytes::Bytes;
use futures::{Stream, stream};
use reqwest::redirect::Policy;
use reqwest::{Client, Request, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use zirbana_document::wire::read;

use crate::account::Provider;
use crate::error::{Call, Exchange, VendorsError, sdk};

pub(crate) fn client() -> Result<Client, VendorsError> { Client::builder().https_only(true).redirect(Policy::none()).build().map_err(VendorsError::Client) }

pub(crate) async fn response(call: &Call, client: Client, request: Request) -> Result<(StatusCode, Bytes), VendorsError> {
    let failed = |source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Answer, source };
    let answer = client.execute(request).await.map_err(failed)?;
    Ok((answer.status(), answer.bytes().await.map_err(failed)?))
}

pub(crate) async fn exchange(call: &Call, builder: RequestBuilder) -> Result<(StatusCode, Bytes), VendorsError> {
    let (client, built) = builder.build_split();
    let request = built.map_err(|source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Token, source })?;
    response(call, client, request).await
}

pub(crate) async fn requested<T: DeserializeOwned>(provider: Provider, builder: RequestBuilder) -> Result<T, VendorsError> {
    let (client, built) = builder.build_split();
    let request = built.map_err(sdk(provider, "build API request"))?;
    let call = Call::request(provider, request.url());
    match response(&call, client, request).await? {
        (status, body) if status.is_success() => read(&body).map_err(|source| VendorsError::Undecoded { call, source }),
        (status, body) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }),
    }
}

pub(crate) fn pages<'request, T: DeserializeOwned + 'request>(
    provider: Provider,
    client: &'request Client,
    token: Option<&'request str>,
    first: Url,
    next: fn(&mut T) -> Option<String>,
) -> impl Stream<Item = Result<T, VendorsError>> + 'request {
    stream::try_unfold((Some(Ok(first)), HashSet::new(), (provider, client, token, next)), async |(url, mut seen, context)| {
        let (target, http, authorization, next_page) = context;
        let Some(url) = url.transpose()? else { return Ok(None) };
        let request = http.get(url.clone());
        let mut page = requested(
            target,
            match authorization {
                Some(credential) => request.bearer_auth(credential),
                None => request,
            },
        )
        .await?;
        let following = next_page(&mut page)
            .map(|link| {
                let followed = url.join(&link).map_err(sdk(target, "decode pagination link"))?;
                (followed.origin() == url.origin() && followed.path() == url.path() && seen.insert(url.clone()) && !seen.contains(&followed))
                    .then_some(followed)
                    .ok_or_else(|| VendorsError::Pagination { provider: target, endpoint: url })
            });
        Ok(Some((page, (following, seen, context))))
    })
}

pub(crate) async fn collect_pages<T, Cursor: Clone + Ord>(
    provider: Provider,
    first: Cursor,
    mut read: impl AsyncFnMut(Cursor) -> Result<(Vec<Result<T, String>>, Result<Option<Cursor>, String>), VendorsError>,
) -> (Vec<T>, Vec<String>) {
    let mut values = Vec::new();
    let mut unresolved = Vec::new();
    let mut seen = BTreeSet::from([first.clone()]);
    let mut cursor = first;
    loop {
        let (rows, next) = match read(cursor).await {
            Ok(page) => page,
            Err(error) => {
                unresolved.push(error.to_string());
                break;
            }
        };
        rows.into_iter().for_each(|row| match row {
            Ok(value) => values.push(value),
            Err(error) => unresolved.push(error),
        });
        match next {
            Ok(None) => break,
            Ok(Some(next)) if seen.insert(next.clone()) => cursor = next,
            Ok(Some(_)) => {
                unresolved.push(format!("{provider} returned a repeated page cursor"));
                break;
            }
            Err(error) => {
                unresolved.push(error);
                break;
            }
        }
    }
    (values, unresolved)
}
