#![feature(array_try_map, default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::{fmt, future::pending};
use std::sync::Arc;

use aws_sdk_s3::primitives::{ByteStream, SdkBody};
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts_tests::{Bytes, Reply, Request};
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};

// --- [MODULES] -------------------------------------------------------------------------

mod buckets;
mod endpoints;
mod host;
mod objects;
mod servers;
mod store;
mod transfers;

// --- [VALUES] --------------------------------------------------------------------------

const B2: &str = "https://s3.us-west-004.backblazeb2.com";
const R2: &str = "https://0a1b.r2.cloudflarestorage.com";
const S3: &str = "https://s3.eu-central-1.amazonaws.com";
const STORE: &str = "http://store.example";

const BUCKET: &str = "files";
const KEY: AccessKey<'static> = AccessKey { id: "current", secret: "secret", session_token: None };

// --- [TYPES] ---------------------------------------------------------------------------

struct Peer(Arc<dyn Fn(&Request<Bytes>) -> Option<Reply> + Send + Sync>);

impl fmt::Debug for Peer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str(stringify!(Peer)) }
}

impl HttpConnector for Peer {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let answer = Arc::clone(&self.0);
        let answering = async move {
            let (head, body) = request.try_into_http1x()?.into_parts();
            let contents = ByteStream::new(body).collect().await?.into_bytes();
            match answer(&Request::from_parts(head, contents)) {
                Some(reply) => Ok::<_, BoxError>(HttpResponse::try_from(reply.map(SdkBody::from))?),
                None => pending().await,
            }
        };
        HttpConnectorFuture::new(async move { answering.await.map_err(ConnectorError::user) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn asked<'request>(request: &'request Request<Bytes>, name: &str) -> Option<&'request str> {
    request.uri().query().unwrap_or_default().split('&').find_map(|pair| pair.strip_prefix(name)).map(|value| value.trim_start_matches('='))
}

fn client(answer: impl Fn(&Request<Bytes>) -> Option<Reply> + Send + Sync + 'static) -> SharedHttpClient {
    let peer = SharedHttpConnector::new(Peer(Arc::new(answer)));
    http_client_fn(move |_, _| peer.clone())
}

fn storage(url: &str, answer: impl Fn(&Request<Bytes>) -> Option<Reply> + Send + Sync + 'static) -> ObjectStorage {
    ObjectStorage::open(Endpoint::new(url, REGION).provider(), &KEY.config(url, REGION).http_client(client(answer)).build())
}
