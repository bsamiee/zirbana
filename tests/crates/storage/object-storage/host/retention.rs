use core::{num::NonZero, time::Duration};
use std::io;
use std::sync::Arc;

use aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextMut;
use aws_sdk_s3::config::{ConfigBag, Intercept, RuntimeComponents};
use aws_sdk_s3::error::BoxError;
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::ObjectLockRetentionMode::{Compliance, Governance};
use aws_sdk_s3::types::{ObjectLockRetention, ObjectLockRetentionMode};
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal, Scope, Supplier};
use zirbana_docker_tests::Service;
use zirbana_faults::Failpoint;
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_object_storage::servers::{Engine, Server};

use super::{Failure, config, every_fault, intact, s3};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOGIN: [&str; 2] = ["administrator", "administrator-secret"];
const KEY: &str = "ledger";
const DAY: i64 = Duration::from_hours(24).as_secs().cast_signed();

#[derive(Debug)]
struct SmallPages;

impl Intercept for SmallPages {
    fn name(&self) -> &'static str { stringify!(SmallPages) }

    fn modify_before_signing(&self, context: &mut BeforeTransmitInterceptorContextMut<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        let request = context.request_mut();
        let paged = request.uri().contains("?versions").then(|| format!("{}&max-keys=2", request.uri()));
        paged.map(|uri| request.set_uri(uri)).transpose()?;
        Ok(())
    }
}

fn storage(endpoint: &str, point: &Arc<Failpoint>) -> ObjectStorage {
    let [id, secret] = LOGIN;
    aws_sdk_s3::Client::from_conf(s3(&config(endpoint, id, secret, point).build()).interceptor(SmallPages).build()).into()
}

async fn apply_retention(storage: &ObjectStorage, name: &str, days: u16) -> Result<(), ProviderError> {
    let bucket = storage.bucket(name).await?.ok_or_else(|| storage.provider().refuse(name, Refusal::Absent))?;
    let spec = BucketSpec { versions: Versions::Locked, expiration_days: NonZero::new(days), ..BucketSpec::default() };
    storage.apply(&bucket, &spec, Uuid::new_v4()).await.map(drop)
}

async fn put_version(s3: &aws_sdk_s3::Client, name: &str) -> Result<(String, DateTime), Failure> {
    let id = s3.put_object().bucket(name).key(KEY).body(ByteStream::from_static(b"row")).send().await?.version_id.ok_or("a versioned bucket")?;
    let begun = s3.head_object().bucket(name).key(KEY).version_id(&id).send().await?.last_modified.ok_or("a written object")?;
    Ok((id, begun))
}

async fn create_lockable_bucket(s3: &aws_sdk_s3::Client) -> Result<String, Failure> {
    let name = Uuid::new_v4().to_string();
    s3.create_bucket().bucket(&name).object_lock_enabled_for_bucket(true).send().await?;
    Ok(name)
}

async fn read_retention(s3: &aws_sdk_s3::Client, name: &str, (id, begun): &(String, DateTime)) -> Result<(ObjectLockRetentionMode, i64), Failure> {
    let retention = s3.get_object_retention().bucket(name).key(KEY).version_id(id).send().await?.retention;
    let (mode, until) = retention.and_then(|retention| retention.mode.zip(retention.retain_until_date)).ok_or("a retention without a mode or an end")?;
    Ok((mode, (until.secs() - begun.secs() + 60) / DAY))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Service::seaweedfs)]
#[case::rustfs(Service::rustfs)]
#[tokio::test]
async fn a_lock_cut_at_any_request_holds_every_version_for_its_days_and_shortens_no_hold(#[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let [login, secret] = LOGIN;
    let endpoint = start(login, secret)?.url();
    let whole = storage(&endpoint, &intact());
    let s3 = whole.s3();
    let before = [None, Some((Governance, 10)), Some((Governance, 50)), Some((Compliance, 5)), Some((Compliance, 90))];
    let locking = every_fault(8, async |point| {
        let name = create_lockable_bucket(s3).await?;
        let mut versions = Vec::new();
        for earlier in &before {
            let version = put_version(s3, &name).await?;
            if let Some((mode, days)) = earlier {
                let retention = ObjectLockRetention::builder().mode(mode.clone()).retain_until_date(DateTime::from_secs(version.1.secs() + days * DAY)).build();
                s3.put_object_retention().bucket(&name).key(KEY).version_id(&version.0).retention(retention).send().await?;
            }
            versions.push(version);
        }
        let ended = point.run(apply_retention(&storage(&endpoint, point), &name, 30)).await;
        for days in [30, 7] {
            apply_retention(&whole, &name, days).await.map_err(|failure| format!("{failure:?} after {ended:?}"))?;
            for (version, earlier) in versions.iter().zip(&before) {
                let (mode, longest) = earlier.clone().unwrap_or((Governance, 0));
                assert_eq!(read_retention(s3, &name, version).await?, (mode, longest.max(30)), "a rule of {days} days after {ended:?}");
            }
        }
        Ok::<_, Failure>(())
    });
    locking.await
}

#[rstest]
#[case::seaweedfs(Service::seaweedfs)]
#[case::rustfs(Service::rustfs)]
#[tokio::test]
async fn a_lock_waits_for_open_uploads_and_a_longer_one_covers_what_was_written_under_the_shorter(#[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let [login, secret] = LOGIN;
    let whole = storage(&start(login, secret)?.url(), &intact());
    let (s3, name) = (whole.s3(), create_lockable_bucket(whole.s3()).await?);
    let upload = s3.create_multipart_upload().bucket(&name).key("open").send().await?.upload_id.ok_or("an open upload")?;
    let refused = apply_retention(&whole, &name, 1).await.map_err(|refused| refused.refusal());
    assert!(matches!(refused, Err(Some(Refusal::State(_)))), "an open upload would escape the lock: {refused:?}");
    s3.abort_multipart_upload().bucket(&name).key("open").upload_id(upload).send().await?;

    apply_retention(&whole, &name, 1).await?;
    let version = put_version(s3, &name).await?;
    apply_retention(&whole, &name, 7).await?;
    assert_eq!(read_retention(s3, &name, &version).await?, (Governance, 7));
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn an_emptied_bucket_loses_held_versions_markers_and_uploads_and_can_go(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let [login, secret] = LOGIN;
    let whole = Server::new(engine, &config(&start(login, secret)?.url(), login, secret, &intact()).build()).storage().clone();
    let (s3, name) = (whole.s3(), create_lockable_bucket(whole.s3()).await?);
    for _ in 0..3 {
        put_version(s3, &name).await?;
    }
    apply_retention(&whole, &name, 30).await?;
    s3.delete_object().bucket(&name).key(KEY).send().await?;
    s3.create_multipart_upload().bucket(&name).key("open").send().await?;
    whole.empty(&name).await?;
    let bucket = whole.bucket(&name).await?.ok_or("the bucket is gone")?;
    whole.delete(&bucket, Uuid::new_v4()).await?;
    assert!(whole.bucket(&name).await?.is_none());
    Ok(())
}
