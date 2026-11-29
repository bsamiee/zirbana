use core::time::Duration;
use std::io;

use http_body_util::BodyExt as _;
use hyper::body::{Body, Bytes};
use hyper::{Request, Response};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connect, HttpConnector};
use hyper_util::rt::TokioExecutor;
use jiff::fmt::friendly::SpanPrinter;
use tokio::time;
use tokio::time::error::Elapsed;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Exchange {
    #[error("the request is no HTTP request")]
    Request(#[source] hyper::http::Error),
    #[error("no connection carried the request")]
    Sent(#[source] Box<hyper_util::client::legacy::Error>),
    #[error("the answer broke off before its end")]
    Broken(#[source] hyper::Error),
    #[error("no answer came within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Stalled { within: Duration },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn client<B>() -> io::Result<Client<HttpsConnector<HttpConnector>, B>>
where
    B: Body + Send,
    B::Data: Send,
{
    Ok(Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build()))
}

pub async fn requested<C, B>(client: &Client<C, B>, within: Duration, request: Request<B>) -> Result<Response<Bytes>, Exchange>
where
    C: Connect + Clone + Send + Sync + 'static,
    B: Body + Send + Unpin + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn core::error::Error + Send + Sync>>,
{
    let stalled = |Elapsed { .. }| Exchange::Stalled { within };
    let answer = time::timeout(within, client.request(request)).await.map_err(stalled)?;
    let (head, mut body) = answer.map_err(|source| Exchange::Sent(Box::new(source)))?.into_parts();
    let mut bytes = Vec::new();
    while let Some(frame) = time::timeout(within, body.frame()).await.map_err(stalled)? {
        if let Some(data) = frame.map_err(Exchange::Broken)?.data_ref() {
            bytes.extend_from_slice(data);
        }
    }
    Ok(Response::from_parts(head, Bytes::from(bytes)))
}
