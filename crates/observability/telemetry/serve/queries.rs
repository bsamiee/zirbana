use core::error::Error;
use std::error::Report;

use axum::extract::{self, State};
use axum::http::header::ACCEPT;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use http_body_util::{BodyExt, Limited};
use jiff::Timestamp;
use reqwest::{Body, Client, Url};
use serde_json::{Map, Value};
use tokio::time::timeout;

use super::{Service, TelemetryServer};
use crate::receive::{Limits, OtlpReceiver};
use crate::storage::{AnyFilter, Filter, Page, Query, QueryKind, StoreError};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENT]

pub async fn fetch<'store, F: Filter>(client: &Client, stores: impl IntoIterator<Item = &'store Url>, query: &Query<F>, limits: Limits) -> Result<Page<F::Record>, StoreError> {
    let mut unanswered = Vec::new();
    for store in stores {
        match ask(client, store, query, limits).await {
            Err(StoreError::Unanswered(failure)) => unanswered.extend(failure),
            answered => return answered,
        }
    }
    Err(StoreError::Unanswered(unanswered))
}

async fn ask<F: Filter>(client: &Client, store: &Url, query: &Query<F>, limits: Limits) -> Result<Page<F::Record>, StoreError> {
    let mut address = store.clone();
    address.set_path(&format!("{}/query/{}", address.path().trim_end_matches('/'), query.filter.kind()));
    let asking = async {
        let response = client.get(address).query(query).timeout(limits.timeout).send().await.map_err(reqwest::Error::without_url)?;
        let (status, limit) = (response.status(), usize::try_from(limits.body_bytes.get()).unwrap_or(usize::MAX));
        let body = Limited::new(Body::from(response), limit).collect().await?.to_bytes();
        if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
            return Ok(Err(StoreError::Query(format!("{status}: {}", String::from_utf8_lossy(&body)))));
        }
        status.is_success().ok_or_else(|| format!("HTTP {status}"))?;
        Ok::<_, Box<dyn Error + Send + Sync>>(Ok(query.filter.decode(&body)?))
    };
    asking.await.unwrap_or_else(|error| Err(StoreError::Unanswered(vec![format!("at {}: {}", store.origin().ascii_serialization(), Report::new(&*error))])))
}

// --- [SERVER]

pub(super) async fn answer(
    State(TelemetryServer(receiver)): State<TelemetryServer>,
    extract::Path(kind): extract::Path<QueryKind>,
    headers: HeaderMap,
    extract::Query(mut fields): extract::Query<Map<String, Value>>,
) -> Result<Response, (StatusCode, String)> {
    let OtlpReceiver { sink: service, limits, .. } = &receiver;
    let resumed = headers.get("last-event-id").and_then(|id| id.to_str().ok());
    fields.extend(resumed.map(|position| ("after".to_owned(), position.into())));
    let query = kind.query(fields.into()).map_err(refusal)?;
    if headers.get(ACCEPT).is_some_and(|accepted| accepted.as_bytes().starts_with(b"text/event-stream")) {
        return Ok(follow(service, query));
    }
    let reading = async {
        let _slot = service.query_slots.acquire().await;
        service.store.read(&query, Timestamp::now()).await
    };
    let read = timeout(limits.timeout, reading).await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "The query did not finish in time. Narrow its period or filters".to_owned()))?;
    read.map(|page| axum::Json(page).into_response()).map_err(refusal)
}

fn refusal(error: StoreError) -> (StatusCode, String) {
    let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
    (status, Report::new(error).to_string())
}

fn follow(service: &Service, query: Query<AnyFilter>) -> Response {
    let mut stopping = service.stopping.subscribe();
    let stopped = async move { drop(stopping.wait_for(|stopping| *stopping).await) };
    let events = service.store.follow(query).take_until(stopped).map(|page| {
        let page = page?;
        Ok::<_, Box<dyn Error + Send + Sync>>(Event::default().id(page.after.to_string()).json_data(&page)?)
    });
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}
