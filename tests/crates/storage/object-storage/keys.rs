use core::{num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::BTreeMap;

use aws_sdk_s3::config::{BehaviorVersion, Region, SharedCredentialsProvider};
use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_types::SdkConfig;
use http::StatusCode;
use rstest::rstest;
use tokio::time::Instant;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_object_storage::tenants::{Engine, Server, Tenancy, TenantChange};

// --- [FIXTURES] ------------------------------------------------------------------------

const KEY: AccessKey<'static> = AccessKey { id: "id", secret: "secret", session_token: None };

#[derive(Debug, Clone, Copy)]
struct Refusing {
    code: &'static str,
    until: Instant,
}

impl HttpConnector for Refusing {
    fn call(&self, _request: HttpRequest) -> HttpConnectorFuture {
        let (status, body) = if Instant::now() < self.until {
            (StatusCode::FORBIDDEN, format!("<Error><Code>{}</Code></Error>", self.code))
        } else {
            (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>".to_owned())
        };
        HttpConnectorFuture::ready(Ok(HttpResponse::new(status.into(), SdkBody::from(body))))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::known_at_once("InvalidAccessKeyId", 0, None, 0..=0)]
#[case::remembered_as_unknown_for_a_minute("InvalidAccessKeyId", 60, None, 60..=61)]
#[case::never_known("InvalidAccessKeyId", 600, Some(StatusCode::UNAUTHORIZED), 90..=91)]
#[case::known_with_another_secret("SignatureDoesNotMatch", 600, Some(StatusCode::FORBIDDEN), 0..=0)]
#[case::known_without_rights("AccessDenied", 600, Some(StatusCode::FORBIDDEN), 0..=0)]
#[tokio::test(start_paused = true)]
async fn a_key_is_waited_for_while_the_server_does_not_know_it(#[case] code: &'static str, #[case] refused: u64, #[case] want: Option<StatusCode>, #[case] seconds: RangeInclusive<u64>) {
    let started = Instant::now();
    let refusing = Refusing { code, until: started + Duration::from_secs(refused) };
    let config = SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(http_client_fn(move |_, _| SharedHttpConnector::new(refusing)))
        .region(Region::from_static("us-east-1"))
        .endpoint_url("http://store.example")
        .credentials_provider(SharedCredentialsProvider::new(KEY.credentials()))
        .build();
    let changes = BTreeMap::from([(Tenancy::from("files"), vec![TenantChange::ConfirmAccess(KEY)])]);
    let stopped = Server::new(Engine::Rustfs, &config).apply(&changes, NonZero::<usize>::MIN).await;
    assert_eq!(stopped.into_values().map(|(_, error)| error.status()).collect::<Vec<_>>(), want.map(Some).into_iter().collect::<Vec<_>>(), "`{code}` for {refused} seconds");
    let waited = started.elapsed().as_secs();
    assert!(seconds.contains(&waited), "{waited} seconds, {seconds:?} expected");
}
