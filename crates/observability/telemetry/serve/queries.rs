use core::error::Error;
use std::error::Report;

use axum::extract::{self, State};
use axum::http::header::ACCEPT;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use http_body_util::{BodyExt, Limited};
use jiff::Timestamp;
use reqwest::{Client, Url};
use tokio::time::timeout;

use super::{Service, TelemetryServer};
use crate::protocol::encoding::read_json;
use crate::receive::{Limits, OtlpReceiver};
use crate::storage::{Filter, FilterVisitor, Page, Query, QueryKind, StoreError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Answering {
    server: TelemetryServer,
    headers: HeaderMap,
    address: Uri,
}

impl FilterVisitor for Answering {
    type Output = BoxFuture<'static, Result<Response, (StatusCode, String)>>;

    fn visit<F: Filter>(self) -> Self::Output {
        let Self { server, headers, address } = self;
        async move {
            let extract::Query(query) = extract::Query::<Query<F>>::try_from_uri(&address).map_err(|refusal| (refusal.status(), refusal.body_text()))?;
            let OtlpReceiver { sink: service, limits, .. } = &server.0;
            if headers.get(ACCEPT).is_some_and(|accepted| accepted.as_bytes().starts_with(b"text/event-stream")) {
                return Ok(follow(service, &headers, query));
            }
            let reading = async {
                let _slot = service.query_slots.acquire().await;
                service.store.read(&query, Timestamp::now()).await
            };
            let read = timeout(limits.timeout, reading).await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "The query did not finish in time. Narrow its period or filters".to_owned()))?;
            let page = read.map_err(|error| {
                let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
                (status, Report::new(error).to_string())
            })?;
            Ok(axum::Json(page).into_response())
        }
        .boxed()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENT]

pub async fn fetch<F: Filter>(client: &Client, receiver: &Url, query: &Query<F>, limits: Limits) -> Result<Page<F::Record>, StoreError> {
    let mut address = receiver.clone();
    address.set_path(&format!("{}/query/{}", address.path().trim_end_matches('/'), F::KIND));
    let transport = |source: reqwest::Error| StoreError::Receiver(source.without_url().into());
    let response = client.get(address).query(query).timeout(limits.timeout).send().await.map_err(transport)?;
    let status = response.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        response.error_for_status_ref().map_err(transport)?;
    }
    let limit = usize::try_from(limits.body_bytes.get()).unwrap_or(usize::MAX);
    let bytes = Limited::new(reqwest::Body::from(response), limit).collect().await.map_err(StoreError::Receiver)?.to_bytes();
    status.is_success().ok_or_else(|| StoreError::Query(format!("{status}: {}", String::from_utf8_lossy(&bytes))))?;
    read_json(&bytes).map_err(|source| StoreError::Receiver(source.into()))
}

// --- [SERVER]

pub(super) async fn answer(State(server): State<TelemetryServer>, extract::Path(kind): extract::Path<QueryKind>, headers: HeaderMap, address: Uri) -> Result<Response, (StatusCode, String)> {
    kind.visit(Answering { server, headers, address }).await
}

fn follow<F: Filter>(service: &Service, headers: &HeaderMap, query: Query<F>) -> Response {
    let resumed = headers.get("last-event-id").and_then(|id| id.to_str().ok()?.parse().ok());
    let pages = service.store.follow(Query { after: resumed.or(query.after), ..query });
    let mut stopping = service.stopping.subscribe();
    let stopped = async move { drop(stopping.wait_for(|stopping| *stopping).await) };
    let events = pages.take_until(stopped).map(|page| {
        let page = page?;
        Ok::<_, Box<dyn Error + Send + Sync>>(Event::default().id(page.after.to_string()).json_data(&page)?)
    });
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}
