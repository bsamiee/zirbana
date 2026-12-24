use http_body_util::{BodyExt, Limited};
use prost::bytes::Bytes;
use reqwest::{Body, Response};

pub(crate) async fn read_body(response: Response, limit: usize) -> reqwest::Result<Option<Bytes>> {
    match Limited::new(Body::from(response), limit).collect().await {
        Ok(collected) => Ok(Some(collected.to_bytes())),
        Err(error) => error.downcast::<reqwest::Error>().map_or(Ok(None), |error| Err(error.without_url())),
    }
}
