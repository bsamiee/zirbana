use core::num::NonZero;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextMut;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{ConfigBag, Intercept, RuntimeComponents};
use aws_sdk_s3::error::{BoxError, ProvideErrorMetadata};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter};
use aws_types::SdkConfig;
use rstest::rstest;
use uuid::Uuid;
use zirbana_docker_tests::{Store, store};
use zirbana_faults::Line;
use zirbana_object_storage::AccessKey;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::seaweedfs::{Grant, Server, Tenancy, TenantChange};

use crate::{Failure, config, every_fault, intact, s3};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Key {
    id: String,
    secret: String,
}

impl Key {
    fn new() -> Self { Self { id: Uuid::new_v4().simple().to_string(), secret: Uuid::new_v4().simple().to_string() } }

    fn config(&self, endpoint: &str, line: &Arc<Line>) -> SdkConfig {
        let retries = RetryConfig::standard().with_initial_backoff(Duration::from_millis(10));
        config(endpoint, &self.id, &self.secret, line).retry_config(retries).build()
    }

    fn client(&self, endpoint: &str) -> aws_sdk_s3::Client { aws_sdk_s3::Client::from_conf(s3(&self.config(endpoint, &intact())).build()) }

    fn server(&self, endpoint: &str, line: &Arc<Line>) -> Server {
        let config = self.config(endpoint, line);
        Server::new(aws_sdk_s3::Client::from_conf(s3(&config).build()), aws_sdk_iam::Client::new(&config))
    }

    fn grant(&self, spec: BucketSpec) -> Grant<'_> { Grant { key: AccessKey { id: &self.id, secret: &self.secret, session_token: None }, spec, .. } }
}

#[derive(Debug)]
struct Refusing {
    lists: AtomicUsize,
    count: usize,
}

impl Intercept for Refusing {
    fn name(&self) -> &'static str { "Refusing" }

    fn modify_before_transmit(&self, context: &mut BeforeTransmitInterceptorContextMut<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        let request = context.request_mut();
        let is_refused = request.uri().contains("list-type") && self.lists.fetch_add(1, Ordering::Relaxed) < self.count;
        is_refused.then(|| request.headers_mut().insert("x-amz-date", "19700101T000000Z"));
        Ok(())
    }
}

fn tenancy(name: &str) -> Tenancy<'_> { Tenancy { user: name.split_once('.').map_or(name, |(_, user)| user), bucket: name } }

fn unique() -> String { format!("files.app-{}", Uuid::new_v4().simple()) }

async fn planned<'key>(server: &Server, name: &str, desired: Option<Grant<'key>>) -> Result<Vec<TenantChange<'key>>, Failure> {
    let observed = server.observe([tenancy(name)], NonZero::<usize>::MIN).await?.remove(&tenancy(name)).ok_or("the tenant was not observed")??;
    observed.plan(tenancy(name), desired).map_err(|refused| format!("{refused:?}").into())
}

async fn reconciled(server: &Server, name: &str, desired: Option<Grant<'_>>) -> Result<(), Failure> {
    let changes = BTreeMap::from([(tenancy(name), planned(server, name, desired).await?)]);
    let stopped = server.apply(&changes, NonZero::<usize>::MIN).await.into_values().next();
    stopped.map_or(Ok(()), |(change, source)| Err(format!("{change:?}: {source:?}").into()))
}

async fn reads(s3: &aws_sdk_s3::Client, bucket: &str) -> bool { s3.get_object().bucket(bucket).key("report").send().await.is_ok() }

async fn written(s3: &aws_sdk_s3::Client, bucket: &str) -> Result<(), Failure> {
    s3.put_object().bucket(bucket).key("report").body(ByteStream::from_static(b"kept")).send().await?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_key_rotation_cut_at_any_request_keeps_the_app_connected_and_is_finished_by_the_next_run() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let owner = administrator.client(&endpoint);
    let server = administrator.server(&endpoint, &intact());
    let archive = LifecycleRule::builder().id("archive").status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix("archive/").build());
    let archive = archive.expiration(LifecycleExpiration::builder().days(90).build()).build()?;
    let locked = BucketSpec { append_only: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let rotating = every_fault(4, async |line| {
        let (name, old, new) = (unique(), Key::new(), Key::new());
        reconciled(&server, &name, Some(old.grant(BucketSpec::default()))).await?;
        let [before, after] = [old.client(&endpoint), new.client(&endpoint)];
        written(&before, &name).await?;
        let rules = BucketLifecycleConfiguration::builder().rules(archive.clone()).build()?;
        owner.put_bucket_lifecycle_configuration().bucket(&name).lifecycle_configuration(rules).send().await?;

        let cut = administrator.server(&endpoint, line);
        let ended = line.until_killed(reconciled(&cut, &name, Some(new.grant(locked)))).await;
        assert!(reads(&before, &name).await || reads(&after, &name).await, "no key reads the bucket after {ended:?}");

        reconciled(&server, &name, Some(new.grant(locked))).await?;
        assert_eq!(planned(&server, &name, Some(new.grant(locked))).await?, [], "a further run changes nothing");
        assert_eq!((reads(&before, &name).await, reads(&after, &name).await), (false, true), "the new key replaced the old one");
        let deleted = after.delete_object().bucket(&name).key("report").send().await;
        assert_eq!(deleted.err().and_then(|error| error.code().map(str::to_owned)).as_deref(), Some("AccessDenied"), "a locked bucket is append-only");
        let kept = owner.get_bucket_lifecycle_configuration().bucket(&name).send().await?;
        assert!(kept.rules().iter().any(|rule| rule.id() == archive.id() && rule.expiration() == archive.expiration()), "a rule of others stays");
        Ok::<_, Failure>(())
    });
    rotating.await
}

#[rstest]
#[case::for_a_moment(1, false)]
#[case::for_good(usize::MAX, true)]
#[tokio::test]
async fn the_old_key_leaves_only_after_the_server_has_accepted_the_new_one(#[case] count: usize, #[case] stays: bool) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let config = administrator.config(&endpoint, &intact());
    let s3 = s3(&config).interceptor(Refusing { lists: AtomicUsize::new(0), count }).build();
    let server = Server::new(aws_sdk_s3::Client::from_conf(s3), aws_sdk_iam::Client::new(&config));
    let (name, old, new) = (unique(), Key::new(), Key::new());
    reconciled(&administrator.server(&endpoint, &intact()), &name, Some(old.grant(BucketSpec::default()))).await?;
    written(&old.client(&endpoint), &name).await?;
    assert_eq!(reconciled(&server, &name, Some(new.grant(BucketSpec::default()))).await.is_err(), stays);
    assert_eq!((reads(&old.client(&endpoint), &name).await, reads(&new.client(&endpoint), &name).await), (stays, true));
    Ok(())
}

#[tokio::test]
async fn a_former_key_reads_until_its_consumers_have_switched() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let server = administrator.server(&endpoint, &intact());
    let (name, old, new) = (unique(), Key::new(), Key::new());
    reconciled(&server, &name, Some(old.grant(BucketSpec::default()))).await?;
    let [before, after] = [old.client(&endpoint), new.client(&endpoint)];
    written(&before, &name).await?;
    let next = Some(new.grant(BucketSpec::default()));
    let both = next.map(|grant| Grant { former: Some(&old.id), ..grant });
    for (desired, holds) in [(both, (true, true)), (next, (false, true))] {
        reconciled(&server, &name, desired).await?;
        assert_eq!((reads(&before, &name).await, reads(&after, &name).await), holds);
        assert_eq!(planned(&server, &name, desired).await?, []);
    }
    Ok(())
}

#[tokio::test]
async fn an_app_whose_request_is_gone_leaves_no_login_and_finds_its_objects_when_it_returns() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let server = administrator.server(&endpoint, &intact());
    let leaving = every_fault(4, async |line| {
        let (name, key) = (unique(), Key::new());
        let app = key.client(&endpoint);
        reconciled(&server, &name, Some(key.grant(BucketSpec::default()))).await?;
        written(&app, &name).await?;
        let cut = administrator.server(&endpoint, line);
        let ended = line.until_killed(reconciled(&cut, &name, None)).await;
        reconciled(&server, &name, None).await.map_err(|failure| format!("{failure} after {ended:?}"))?;
        assert_eq!(planned(&server, &name, None).await?, []);
        assert!(!reads(&app, &name).await, "a key of a removed request still reads");
        let left = server.observe([tenancy(&name)], NonZero::<usize>::MIN).await?.remove(&tenancy(&name)).ok_or("the tenant was not observed")??;
        assert!(left.user.is_none() && left.bucket.is_some(), "the login goes and the bucket stays");
        reconciled(&server, &name, Some(key.grant(BucketSpec::default()))).await?;
        assert!(reads(&app, &name).await, "the app finds its object again");
        Ok::<_, Failure>(())
    });
    leaving.await
}

#[tokio::test]
async fn an_app_returns_to_a_bucket_that_was_lost_with_a_new_key() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let server = administrator.server(&endpoint, &intact());
    let (name, old, new) = (unique(), Key::new(), Key::new());
    reconciled(&server, &name, Some(old.grant(BucketSpec::default()))).await?;
    administrator.client(&endpoint).delete_bucket().bucket(&name).send().await?;
    reconciled(&server, &name, Some(new.grant(BucketSpec::default()))).await?;
    assert_eq!(planned(&server, &name, Some(new.grant(BucketSpec::default()))).await?, []);
    Ok(())
}
