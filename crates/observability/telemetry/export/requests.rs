use core::{cmp::Reverse, fmt::Display, iter, time::Duration};
use std::{borrow::Cow, io};

use backon::{ExponentialBuilder, Retryable};
use http_body_util::{BodyExt, Limited};
use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use prost::{Message, bytes::Bytes};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Body, Client, Url};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use tonic::{Code, Status};
use tonic_types::StatusExt;

use super::{Answer, DeliveryError, Disposition};
use crate::protocol::encoding::{excerpt, read_json};
use crate::protocol::exchange::{ExportResponse, PROVENANCE, STORE_ID};
use crate::signals::retry_delay;
use crate::{Acceptance, Batch, Payload, Protocol};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Route {
    pub(super) client: Client,
    pub(crate) endpoint: Url,
    pub(super) protocol: Protocol,
    pub(super) headers: HeaderMap,
    pub(crate) timeout: Option<Duration>,
    pub(super) request_bytes: usize,
    pub(super) response_bytes: usize,
    pub(super) is_compressed: bool,
    pub(crate) identify_batches: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Route {
    pub(super) async fn deliver(&self, payload: &Payload) -> Result<Acceptance, DeliveryError> {
        let body = self.encode(payload.clone()).await?;
        let mut headers = self.headers.clone();
        let stated = payload.provenance.filter(|_| self.identify_batches).and_then(|provenance| HeaderValue::try_from(serde_json::to_string(&provenance).ok()?).ok());
        headers.extend(stated.map(|stated| (PROVENANCE, stated)));
        let (started, limit) = (Instant::now(), self.timeout.unwrap_or(Duration::MAX));
        let attempts = (|| self.attempt(&headers, body.clone())).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| match failure.disposition() {
            Disposition::Retryable { after } => planned.map(|delay| delay.max(after)).filter(|delay| started.elapsed().saturating_add(*delay) < limit),
            Disposition::Refused | Disposition::Waiting => None,
        });
        timeout(limit, attempts).await?
    }

    async fn encode(&self, Payload { signal, protobuf, .. }: Payload) -> Result<Bytes, DeliveryError> {
        let (protocol, is_compressed, limit) = (self.protocol, self.is_compressed, self.request_bytes);
        let encoding = spawn_blocking(move || -> Result<Bytes, DeliveryError> {
            let message = match protocol {
                Protocol::Grpc | Protocol::HttpProtobuf => protobuf,
                Protocol::HttpJson => Batch::decode(signal, Protocol::HttpProtobuf, &protobuf).map_err(io::Error::other)?.encode(protocol).map_err(io::Error::from)?.into(),
            };
            (message.len() <= limit).ok_or(DeliveryError::RequestSize { limit })?;
            Ok(protocol.pack(message, is_compressed)?)
        });
        encoding.await.map_err(io::Error::from)?
    }

    async fn attempt(&self, headers: &HeaderMap, body: Bytes) -> Result<Acceptance, DeliveryError> {
        let response = self.client.post(self.endpoint.clone()).headers(headers.clone()).body(body).send().await.map_err(reqwest::Error::without_url)?;
        let (status, headers, limit) = (response.status(), response.headers().clone(), self.response_bytes);
        let reply = Limited::new(Body::from(response), limit).collect().await;
        if !status.is_success() {
            let advice = headers.get(RETRY_AFTER).and_then(|value| retry_delay(value.to_str().ok()?, Timestamp::now()));
            let answer = Answer::Http(status);
            return Err(DeliveryError::Answered { answer, disposition: answer.disposition(advice), message: reply.ok().and_then(|reply| self.refusal(&reply.to_bytes())) });
        }
        let reply = reply.map_err(|error| error.downcast::<reqwest::Error>().map_or(DeliveryError::ResponseSize { limit }, |error| error.without_url().into()))?;
        let ended = reply.trailers().into_iter().chain([&headers]).find_map(Status::from_header_map);
        let stated = match (self.protocol, ended) {
            (Protocol::Grpc, None) => return Err(self.outside("the reply holds no gRPC status")),
            (Protocol::Grpc, Some(refused)) if refused.code() != Code::Ok => return Err(self.grpc_failure(&refused)),
            (Protocol::Grpc, Some(_)) => Some(Protocol::Grpc),
            (Protocol::HttpProtobuf | Protocol::HttpJson, _) => Protocol::from_headers(&headers).filter(|stated| *stated != Protocol::Grpc),
        };
        let reply = reply.to_bytes();
        let response = if reply.is_empty() {
            ExportResponse::default()
        } else {
            let stated = stated.ok_or_else(|| self.outside(format_args!("a reply of type {:?} to {}", headers.get(CONTENT_TYPE), self.protocol.content_type())))?;
            let message = stated.unpack(reply, false, limit as u64).map_err(|error| self.outside(error))?.ok_or(DeliveryError::ResponseSize { limit })?;
            stated.decode(&message).map_err(|error| self.outside(error))?
        };
        let partial = response.partial_success.unwrap_or_default();
        Ok(Acceptance {
            store: headers.get(STORE_ID).and_then(|id| id.to_str().ok()?.parse().ok()),
            rejected: u64::try_from(partial.rejected).map_err(|error| self.outside(error))?,
            message: self.diagnostic(&partial.error_message),
        })
    }

    // --- [REFUSALS]

    fn grpc_failure(&self, status: &Status) -> DeliveryError {
        let answer = Answer::Grpc(status.code());
        let is_oversized = status.message().starts_with("Error, decoded message length too large:");
        let advice = status.get_details_retry_info().map(|advice| advice.retry_delay.unwrap_or_default());
        let disposition = if is_oversized { Disposition::Refused } else { answer.disposition(advice) };
        DeliveryError::Answered { answer, disposition, message: self.diagnostic(status.message()) }
    }

    fn refusal(&self, body: &[u8]) -> Option<String> {
        let json = || self.diagnostic(read_json::<serde_json::Value>(body).ok()?.get("message")?.as_str()?);
        let protobuf = || self.diagnostic(&tonic_types::Status::decode(body).ok()?.message);
        json().or_else(protobuf).or_else(|| self.diagnostic(str::from_utf8(body).ok()?))
    }

    fn outside(&self, reason: impl Display) -> DeliveryError { DeliveryError::Response(self.diagnostic(&reason.to_string()).unwrap_or_default()) }

    fn diagnostic(&self, text: &str) -> Option<String> {
        let sensitive = self.headers.iter().filter(|(_, value)| value.is_sensitive()).filter_map(|(name, value)| Some((name, str::from_utf8(value.as_bytes()).ok()?)));
        let headers = sensitive.flat_map(|(name, value)| iter::once(value).chain(value.split_once(' ').filter(|_| *name == AUTHORIZATION).map(|(_, token)| token.trim())));
        let login = [self.endpoint.username(), self.endpoint.password().unwrap_or_default()].into_iter().flat_map(|part| [Cow::Borrowed(part), percent_decode_str(part).decode_utf8_lossy()]);
        let secrets = headers.map(Cow::Borrowed).chain(login).chain(self.endpoint.query_pairs().map(|(_, value)| value));
        let mut secrets = secrets.filter(|secret| !secret.is_empty()).collect::<Vec<_>>();
        secrets.sort_unstable_by_key(|secret| Reverse(secret.len()));
        excerpt(&secrets.iter().fold(text.to_owned(), |text, secret| text.replace(&**secret, "[redacted]")))
    }
}
