use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::Arc;

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter};
use aws_types::SdkConfig;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana_docker_tests::{Store, store};
use zirbana_faults::Line;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::seaweedfs::{Grant, Server, Tenancy, TenantChange};

use crate::{Failure, config, every_fault, intact, s3};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Key(SecretString, SecretString);

impl Key {
    fn new() -> Self { Self(Uuid::new_v4().simple().to_string().into(), Uuid::new_v4().simple().to_string().into()) }

    fn config(&self, endpoint: &str, line: &Arc<Line>) -> SdkConfig { config(endpoint, self.0.expose_secret(), self.1.expose_secret(), line).build() }

    fn client(&self, endpoint: &str) -> aws_sdk_s3::Client { aws_sdk_s3::Client::from_conf(s3(&self.config(endpoint, &intact())).build()) }

    fn server(&self, endpoint: &str, line: &Arc<Line>) -> Server {
        let config = self.config(endpoint, line);
        Server::new(aws_sdk_s3::Client::from_conf(s3(&config).build()), aws_sdk_iam::Client::new(&config))
    }
}

fn tenancy(name: &str) -> Tenancy<'_> { Tenancy { user: name.split_once('.').map_or(name, |(_, user)| user), bucket: name } }

async fn planned(server: &Server, name: &str, key: &Key, spec: BucketSpec) -> Result<Vec<TenantChange>, Failure> {
    let observed = server.observe([tenancy(name)], NonZero::<usize>::MIN).await.remove(&tenancy(name)).ok_or("the tenant was not observed")?;
    observed.and_then(|tenant| tenant.plan(tenancy(name), Some(Grant { key: key.0.expose_secret(), spec, .. }))).map_err(|refused| format!("{refused:?}").into())
}

async fn reconciled(server: &Server, name: &str, key: &Key, spec: BucketSpec) -> Result<(), Failure> {
    let changes = BTreeMap::from([(tenancy(name), planned(server, name, key, spec).await?)]);
    let failed = server.apply(&changes, |_| Some((&key.0, &key.1)), NonZero::<usize>::MIN).await.into_values().find_map(|outcome| outcome.failed);
    failed.map_or(Ok(()), |(change, source)| Err(format!("{change:?}: {source:?}").into()))
}

async fn reads(s3: &aws_sdk_s3::Client, bucket: &str) -> bool { s3.get_object().bucket(bucket).key("report").send().await.is_ok() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_key_rotation_cut_at_any_request_keeps_the_app_connected_and_is_finished_by_the_next_run() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, administrator.0.expose_secret(), administrator.1.expose_secret())?;
    let owner = administrator.client(&endpoint);
    let server = administrator.server(&endpoint, &intact());
    let archive = LifecycleRule::builder().id("archive").status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix("archive/").build());
    let archive = archive.expiration(LifecycleExpiration::builder().days(90).build()).build()?;
    let locked = BucketSpec { append_only: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let rotating = every_fault(4, async |line| {
        let (name, old, new) = (format!("files.app-{}", Uuid::new_v4().simple()), Key::new(), Key::new());
        reconciled(&server, &name, &old, BucketSpec::default()).await?;
        let [before, after] = [old.client(&endpoint), new.client(&endpoint)];
        before.put_object().bucket(&name).key("report").body(ByteStream::from_static(b"kept")).send().await?;
        let rules = BucketLifecycleConfiguration::builder().rules(archive.clone()).build()?;
        owner.put_bucket_lifecycle_configuration().bucket(&name).lifecycle_configuration(rules).send().await?;

        let cut = administrator.server(&endpoint, line);
        let ended = line.until_killed(reconciled(&cut, &name, &new, locked)).await;
        assert!(reads(&before, &name).await || reads(&after, &name).await, "no key reads the bucket after {ended:?}");

        reconciled(&server, &name, &new, locked).await?;
        assert_eq!(planned(&server, &name, &new, locked).await?, [], "a further run changes nothing");
        assert_eq!((reads(&before, &name).await, reads(&after, &name).await), (false, true), "the new key replaced the old one");
        let deleted = after.delete_object().bucket(&name).key("report").send().await;
        assert_eq!(deleted.err().and_then(|error| error.code().map(str::to_owned)).as_deref(), Some("AccessDenied"), "a locked bucket is append-only");
        let rules = owner.get_bucket_lifecycle_configuration().bucket(&name).send().await?;
        assert!(rules.rules().iter().any(|rule| rule.id() == archive.id() && rule.expiration() == archive.expiration()), "a rule of others stays");
        Ok::<_, Failure>(())
    });
    rotating.await
}

#[tokio::test]
async fn an_app_returns_to_a_bucket_that_was_lost_with_a_new_key() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, administrator.0.expose_secret(), administrator.1.expose_secret())?;
    let server = administrator.server(&endpoint, &intact());
    let (name, old, new) = ("files.app", Key::new(), Key::new());
    reconciled(&server, name, &old, BucketSpec::default()).await?;
    administrator.client(&endpoint).delete_bucket().bucket(name).send().await?;
    reconciled(&server, name, &new, BucketSpec::default()).await?;
    assert_eq!(planned(&server, name, &new, BucketSpec::default()).await?, []);
    Ok(())
}
