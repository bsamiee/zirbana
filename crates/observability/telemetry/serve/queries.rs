use core::error::Error;
use std::error::Report;
use std::sync::Arc;

use axum::extract::{self, State};
use axum::http::header::ACCEPT;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Router, routing::get};
use futures::StreamExt;
use http_body_util::{BodyExt, Limited};
use jiff::Timestamp;
use reqwest::{Client, Url};
use tokio::time::timeout;

use super::ServerState;
use crate::protocol::encoding::read_json;
use crate::receive::Limits;
use crate::storage::{BatchFilter, CopyFilter, ErrorFilter, Filter, Query, QueueQuery, ReleaseFilter, Request, RouteFilter, SeriesFilter, ServiceFilter, StoreError, TraceFilter};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENT]

pub async fn fetch<Q: Request>(client: &Client, receiver: &Url, request: &Q, limits: Limits) -> Result<Q::Response, StoreError> {
    let mut address = receiver.clone();
    address.set_path(&format!("{}/query/{}", address.path().trim_end_matches('/'), Q::KIND));
    let transport = |source: reqwest::Error| StoreError::Receiver(source.without_url().into());
    let response = client.get(address).query(request).timeout(limits.timeout).send().await.map_err(transport)?;
    let status = response.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        response.error_for_status_ref().map_err(transport)?;
    }
    let bytes = Limited::new(reqwest::Body::from(response), limits.body_bytes.get() as usize).collect().await.map_err(StoreError::Receiver)?.to_bytes();
    status.is_success().ok_or_else(|| StoreError::Query(format!("{status}: {}", String::from_utf8_lossy(&bytes))))?;
    read_json(&bytes).map_err(|source| StoreError::Receiver(source.into()))
}

// --- [SERVER]

pub(super) fn routes() -> Router<Arc<ServerState>> {
    let followed = [
        followed::<BatchFilter>,
        followed::<CopyFilter>,
        followed::<ErrorFilter>,
        followed::<ReleaseFilter>,
        followed::<RouteFilter>,
        followed::<SeriesFilter>,
        followed::<ServiceFilter>,
        followed::<TraceFilter>,
    ];
    let queues = async |State(server): State<Arc<ServerState>>, extract::Query(query): extract::Query<QueueQuery>| read(&server, &query).await;
    followed.into_iter().fold(Router::new().route(&path::<QueueQuery>(), get(queues)), |routes, add| add(routes))
}

fn followed<F: Filter>(routes: Router<Arc<ServerState>>) -> Router<Arc<ServerState>> { routes.route(&path::<Query<F>>(), get(answer::<F>)) }

fn path<Q: Request>() -> String { format!("/query/{}", Q::KIND) }

async fn answer<F: Filter>(State(server): State<Arc<ServerState>>, headers: HeaderMap, extract::Query(query): extract::Query<Query<F>>) -> Result<Response, (StatusCode, String)> {
    let is_live = headers.get(ACCEPT).is_some_and(|accepted| accepted.as_bytes().starts_with(b"text/event-stream"));
    if is_live { Ok(follow(&server, &headers, query)) } else { read(&server, &query).await }
}

async fn read<Q: Request>(server: &ServerState, request: &Q) -> Result<Response, (StatusCode, String)> {
    let reading = async {
        let _slot = server.query_slots.acquire().await;
        server.store.read(request, Timestamp::now()).await
    };
    let response = timeout(server.limits.timeout, reading).await;
    let response = response.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "The query did not finish in time. Narrow its period or filters".to_owned()))?;
    response.map(|records| axum::Json(records).into_response()).map_err(|error| {
        let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
        (status, Report::new(error).to_string())
    })
}

fn follow<F: Filter>(server: &ServerState, headers: &HeaderMap, query: Query<F>) -> Response {
    let resumed = headers.get("last-event-id").and_then(|id| id.to_str().ok()?.parse().ok());
    let pages = server.store.follow(Query { after: resumed.or(query.after), ..query });
    let mut stopping = server.stopping.subscribe();
    let stopped = async move { drop(stopping.wait_for(|stopping| *stopping).await) };
    let events = pages.take_until(stopped).map(|page| {
        let page = page?;
        Ok::<_, Box<dyn Error + Send + Sync>>(Event::default().id(page.after.to_string()).json_data(&page)?)
    });
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}
