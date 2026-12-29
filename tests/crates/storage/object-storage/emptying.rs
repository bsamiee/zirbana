use std::{sync::Arc, sync::nonpoison::Mutex};

use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use http::StatusCode;
use zirbana_accounts::{ProviderError, aws_sdk::AccessKey};
use zirbana_object_storage::ObjectStorage;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Unversioned {
    deleted: Arc<Mutex<Vec<String>>>,
}

impl HttpConnector for Unversioned {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (path, query) = request.uri().split_once('?').unwrap_or((request.uri(), ""));
        let (status, body) = match request.method() {
            "GET" if query.contains("list-type=2") => (
                StatusCode::OK,
                "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>page</Key><ETag>\"one\"</ETag></Contents><Contents><Key>row</Key><ETag>\"two\"</ETag></Contents></ListBucketResult>",
            ),
            "GET" if query.contains("uploads") => (StatusCode::OK, "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>"),
            "DELETE" => {
                self.deleted.lock().extend(path.rsplit('/').next().map(str::to_owned));
                (StatusCode::NO_CONTENT, "")
            }
            _ => (StatusCode::NOT_IMPLEMENTED, "<Error><Code>NotImplemented</Code></Error>"),
        };
        HttpConnectorFuture::ready(Ok(HttpResponse::new(status.into(), SdkBody::from(body))))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_bucket_without_versions_is_emptied_through_its_objects() -> Result<(), ProviderError> {
    let store = Unversioned::default();
    let shared = store.clone();
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    let storage = ObjectStorage::cloudflare("https://0a1b.r2.cloudflarestorage.com", AccessKey { id: "id", secret: "secret", session_token: None }).configured(|config| config.http_client(client));
    storage.empty("files").await?;
    let mut deleted = store.deleted.lock().clone();
    deleted.sort();
    assert_eq!(deleted, ["page", "row"]);
    Ok(())
}
