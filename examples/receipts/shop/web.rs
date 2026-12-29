use core::{error::Error, net::Ipv4Addr};
use std::env;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::Deserialize;
use shop::{Orders, resources};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Price {
    cents: i64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn place(State(orders): State<Orders>, Path(id): Path<String>, Query(Price { cents }): Query<Price>) -> Result<StatusCode, StatusCode> {
    orders.place(&id, cents).await.map(|_| StatusCode::ACCEPTED).map_err(unavailable)
}

async fn receipt(State(orders): State<Orders>, Path(id): Path<String>) -> Result<String, StatusCode> {
    orders.receipt(&id).await.map_err(unavailable)?.map(|receipt| receipt.to_string()).ok_or(StatusCode::NOT_FOUND)
}

fn unavailable(error: impl Error) -> StatusCode {
    eprintln!("{error}");
    StatusCode::INTERNAL_SERVER_ERROR
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let orders = Orders::connect(&resources::DB.read()?, resources::RECEIPTS.read()?).await?;
    let routes = Router::new().route("/", get("orders")).route("/orders/{id}", post(place)).route("/orders/{id}/receipt", get(receipt)).with_state(orders);
    let port = env::var("PORT")?.parse::<u16>()?;
    let mut terminated = signal(SignalKind::terminate())?;
    let server = axum::serve(TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?, routes);
    Ok(server.with_graceful_shutdown(async move { _ = terminated.recv().await }).await?)
}
