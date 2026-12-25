use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::sync::Arc;

use aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextMut;
use aws_sdk_s3::config::{ConfigBag, Intercept, RuntimeComponents};
use aws_sdk_s3::error::BoxError;
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::ObjectLockRetentionMode::{Compliance, Governance};
use aws_sdk_s3::types::{ObjectLockRetention, ObjectLockRetentionMode};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::result::ConnectorError;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal, Supplier};
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Line, wire};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{BucketChange, BucketSpec};

use crate::{Failure, config, every_fault, intact, s3};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOGIN: [&str; 2] = ["administrator", "administrator-secret"];
const KEY: &str = "ledger";
const ABSENT: &str = "ObjectLockConfigurationNotFoundError";
const DAY: i64 = Duration::from_hours(24).as_secs().cast_signed();

#[derive(Debug)]
struct SmallPages;

impl Intercept for SmallPages {
    fn name(&self) -> &'static str { "SmallPages" }

    fn modify_before_signing(&self, context: &mut BeforeTransmitInterceptorContextMut<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        let request = context.request_mut();
        let paged = request.uri().contains("?versions").then(|| format!("{}&max-keys=2", request.uri()));
        paged.map(|uri| request.set_uri(uri)).transpose()?;
        Ok(())
    }
}

#[derive(Debug)]
struct Dialect {
    held: SharedHttpConnector,
    absent: &'static str,
}

impl HttpConnector for Dialect {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (held, absent, is_hold) = (self.held.clone(), self.absent, request.uri().contains("retention"));
        HttpConnectorFuture::new(async move {
            let mut answer = held.call(request).await?;
            if is_hold {
                let body = ByteStream::new(answer.take_body()).collect().await.map_err(|source| ConnectorError::io(source.into()))?.into_bytes();
                answer.headers_mut().remove("content-length");
                *answer.body_mut() = String::from_utf8_lossy(&body).replace(ABSENT, absent).into();
            }
            Ok(answer)
        })
    }
}

fn storage(endpoint: &str, absent: &'static str, line: &Arc<Line>) -> ObjectStorage {
    let [id, secret] = LOGIN;
    let client = aws_smithy_http_client::Builder::new().build_http();
    let spoken = http_client_fn(move |settings, components| SharedHttpConnector::new(Dialect { held: client.http_connector(settings, components), absent }));
    let config = config(endpoint, id, secret, line).http_client(wire::sdk(spoken, line)).build();
    aws_sdk_s3::Client::from_conf(s3(&config).interceptor(SmallPages).build()).into()
}

async fn locked(storage: &ObjectStorage, name: &str, days: u32) -> Result<(), Failure> {
    let found = storage.bucket(name).await?.ok_or("the bucket is there")?;
    let spec = BucketSpec { append_only: true, expiration_days: NonZero::new(days), ..BucketSpec::default() };
    storage.apply(&found, &spec, Uuid::new_v4()).await?;
    Ok(())
}

async fn hold(s3: &aws_sdk_s3::Client, name: &str, id: &str, written: &DateTime) -> Result<(ObjectLockRetentionMode, i64), Failure> {
    let held = s3.get_object_retention().bucket(name).key(KEY).version_id(id).send().await?.retention.and_then(|hold| hold.mode.zip(hold.retain_until_date));
    let (mode, until) = held.ok_or("a hold without a mode or an end")?;
    Ok((mode, (until.secs() - written.secs() + 60) / DAY))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Store::Seaweedfs, ABSENT)]
#[case::rustfs(Store::Rustfs, ABSENT)]
#[case::as_amazon_answers(Store::Seaweedfs, "NoSuchObjectLockConfiguration")]
#[tokio::test]
async fn a_lock_cut_at_any_request_holds_older_versions_for_the_stated_days_and_shortens_no_hold(#[case] kind: Store, #[case] absent: &'static str) -> Result<(), Failure> {
    let [login, secret] = LOGIN;
    let endpoint = store(kind, login, secret)?;
    let whole = storage(&endpoint, absent, &intact());
    let s3 = whole.s3();
    let before = [None, Some((Governance, 10)), Some((Governance, 50)), Some((Compliance, 5)), Some((Compliance, 90))];
    let locking = every_fault(8, async |line| {
        let name = Uuid::new_v4().to_string();
        s3.create_bucket().bucket(&name).object_lock_enabled_for_bucket(true).send().await?;
        let mut versions = Vec::new();
        for hold in &before {
            let id = s3.put_object().bucket(&name).key(KEY).body(ByteStream::from_static(b"row")).send().await?.version_id.ok_or("a versioned bucket")?;
            let written = s3.head_object().bucket(&name).key(KEY).version_id(&id).send().await?.last_modified.ok_or("a written object")?;
            if let Some((mode, days)) = hold {
                let retention = ObjectLockRetention::builder().mode(mode.clone()).retain_until_date(DateTime::from_secs(written.secs() + days * DAY)).build();
                s3.put_object_retention().bucket(&name).key(KEY).version_id(&id).retention(retention).send().await?;
            }
            versions.push((id, written));
        }
        let upload = s3.create_multipart_upload().bucket(&name).key("open").send().await?.upload_id.ok_or("an open upload")?;
        let early = locked(&whole, &name, 1).await.map_err(<dyn Error + Send + Sync>::downcast::<ProviderError>);
        assert!(matches!(&early, Err(Ok(refused)) if matches!(refused.refusal(), Some(Refusal::State(_)))), "an upload that is open would escape the lock, found {early:?}");
        s3.abort_multipart_upload().bucket(&name).key("open").upload_id(upload).send().await?;

        let ended = line.until_killed(locked(&storage(&endpoint, absent, line), &name, 30)).await;
        for days in [30, 7] {
            locked(&whole, &name, days).await.map_err(|failure| format!("{failure:?} after {ended:?}"))?;
            for ((id, written), hold_before) in versions.iter().zip(&before) {
                let (mode, held) = hold_before.clone().unwrap_or((Governance, 0));
                assert_eq!(hold(s3, &name, id, written).await?, (mode, held.max(30)), "a rule of {days} days after {ended:?}");
            }
        }
        Ok::<_, Failure>(())
    });
    locking.await?;

    let name = Uuid::new_v4().to_string();
    s3.create_bucket().bucket(&name).object_lock_enabled_for_bucket(true).send().await?;
    locked(&whole, &name, 30).await?;
    whole.change_bucket(&name, &BucketChange::PutObjectLock { retention_days: Some(7) }).await?;
    let written = s3.put_object().bucket(&name).key(KEY).body(ByteStream::from_static(b"row")).send().await?.version_id.ok_or("a versioned bucket")?;
    whole.change_bucket(&name, &BucketChange::PutObjectLock { retention_days: Some(30) }).await?;
    locked(&whole, &name, 30).await?;
    let begun = s3.head_object().bucket(&name).key(KEY).version_id(&written).send().await?.last_modified.ok_or("a written object")?;
    let (_, days) = hold(s3, &name, &written, &begun).await?;
    assert_eq!(days, 30, "a version written while the rule was shorter is extended by the run that finishes the change");
    Ok(())
}
