#[cfg(any(feature = "export", feature = "prometheus"))]
use http_body_util::{BodyExt, Collected, Limited};
use prost::bytes::Bytes;
#[cfg(feature = "export")]
use prost::bytes::{Buf, BufMut};
#[cfg(any(feature = "export", feature = "prometheus"))]
use reqwest::{Body, Response};
#[cfg(feature = "export")]
use tonic::Status;
#[cfg(feature = "export")]
use tonic::codec::{DecodeBuf, Decoder, EncodeBuf, Encoder};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg(feature = "export")]
pub(crate) struct EncodedMessage;

#[cfg(feature = "export")]
impl Encoder for EncodedMessage {
    type Error = Status;
    type Item = Bytes;

    fn encode(&mut self, message: Bytes, frame: &mut EncodeBuf<'_>) -> Result<(), Status> {
        frame.put(message);
        Ok(())
    }
}

#[cfg(feature = "export")]
impl Decoder for EncodedMessage {
    type Error = Status;
    type Item = Bytes;

    fn decode(&mut self, message: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> { Ok(Some(message.copy_to_bytes(message.remaining()))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "export", feature = "prometheus"))]
pub(crate) async fn read_body(response: Response, limit: usize) -> reqwest::Result<Option<Collected<Bytes>>> {
    match Limited::new(Body::from(response), limit).collect().await {
        Ok(collected) => Ok(Some(collected)),
        Err(error) => error.downcast::<reqwest::Error>().map_or(Ok(None), |error| Err(error.without_url())),
    }
}
