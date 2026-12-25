#[cfg(feature = "export")]
use core::net::IpAddr;

#[cfg(any(feature = "export", feature = "prometheus"))]
use http_body_util::{BodyExt, Collected, Limited};
use prost::bytes::Bytes;
#[cfg(any(feature = "export", feature = "receive"))]
use prost::bytes::{Buf, BufMut};
#[cfg(feature = "export")]
use reqwest::Url;
#[cfg(any(feature = "export", feature = "prometheus"))]
use reqwest::{Body, Response};
#[cfg(any(feature = "export", feature = "receive"))]
use tonic::Status;
#[cfg(any(feature = "export", feature = "receive"))]
use tonic::codec::{DecodeBuf, Decoder, EncodeBuf, Encoder};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg(any(feature = "export", feature = "receive"))]
pub(crate) struct EncodedMessage;

#[cfg(any(feature = "export", feature = "receive"))]
impl Encoder for EncodedMessage {
    type Error = Status;
    type Item = Bytes;

    fn encode(&mut self, message: Bytes, frame: &mut EncodeBuf<'_>) -> Result<(), Status> {
        frame.put(message);
        Ok(())
    }
}

#[cfg(any(feature = "export", feature = "receive"))]
impl Decoder for EncodedMessage {
    type Error = Status;
    type Item = Bytes;

    fn decode(&mut self, message: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> { Ok(Some(message.copy_to_bytes(message.remaining()))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "export")]
pub(crate) fn is_local(url: &Url) -> bool { url.host_str().is_some_and(|host| host == "localhost" || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|address| address.is_loopback())) }

#[cfg(any(feature = "export", feature = "prometheus"))]
pub(crate) async fn read_body(response: Response, limit: usize) -> reqwest::Result<Option<Collected<Bytes>>> {
    match Limited::new(Body::from(response), limit).collect().await {
        Ok(collected) => Ok(Some(collected)),
        Err(error) => error.downcast::<reqwest::Error>().map_or(Ok(None), |error| Err(error.without_url())),
    }
}
