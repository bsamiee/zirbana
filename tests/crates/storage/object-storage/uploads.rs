use core::num::NonZero;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use aws_sdk_s3::primitives::{DateTime, SdkBody};
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::http::StatusCode;
use rstest::rstest;
use zirbana_accounts::ProviderError;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_object_storage::{AddressingStyle, ObjectStorage};

// --- [FIXTURES] ------------------------------------------------------------------------

const UPLOADS: &str = "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated>\
    <Upload><Key>video</Key><UploadId>idle</UploadId><Initiated>1970-01-01T00:00:10Z</Initiated></Upload>\
    <Upload><Key>video</Key><UploadId>late</UploadId><Initiated>1970-01-01T00:01:00Z</Initiated></Upload>\
    <Upload><Key>video</Key><UploadId>receiving</UploadId><Initiated>1970-01-01T00:00:10Z</Initiated></Upload></ListMultipartUploadsResult>";

#[derive(Debug, Clone, Default)]
struct Store(Arc<Mutex<Vec<String>>>);

impl HttpConnector for Store {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let upload = request.uri().split_once("uploadId=").map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_owned());
        let (status, body) = match (request.method(), upload.as_deref()) {
            (_, None) => (200, UPLOADS.to_owned()),
            ("GET", Some(id)) => {
                let second = if id == "receiving" { 50 } else { 20 };
                (200, format!("<ListPartsResult><IsTruncated>false</IsTruncated><Part><PartNumber>1</PartNumber><LastModified>1970-01-01T00:00:{second}Z</LastModified></Part></ListPartsResult>"))
            }
            _ => (204, String::new()),
        };
        self.0.lock().extend(upload.map(|id| format!("{} {id}", request.method())));
        let answer = StatusCode::try_from(status).map(|status| HttpResponse::new(status, SdkBody::from(body)));
        HttpConnectorFuture::ready(answer.map_err(|source| ConnectorError::user(source.into())))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::another_key("audio", 40, &[])]
#[case::begun_after_the_time("video", 5, &[])]
#[case::received_before_the_time("video", 40, &["GET idle", "DELETE idle", "GET receiving"])]
#[tokio::test]
async fn an_upload_its_listing_excludes_costs_no_request_of_its_own(#[case] key: &str, #[case] until: i64, #[case] want: &[&str]) -> Result<(), ProviderError> {
    let asked = Store::default();
    let shared = asked.clone();
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    let login = AccessKey { id: "current", secret: "secret", session_token: None };
    let storage = ObjectStorage::compatible("http://store.example", "us-east-1", login, AddressingStyle::Path).configured(|config| config.http_client(client));
    let failed = storage.abort_uploads("files", "", |held, received| held == key && received <= DateTime::from_secs(until), NonZero::<usize>::MIN).await?;
    assert_eq!(failed.len(), 0, "{failed:?}");
    assert_eq!(*asked.0.lock(), want, "uploads of {key} until second {until}");
    Ok(())
}
