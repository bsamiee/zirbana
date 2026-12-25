use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;
use aws_types::SdkConfig;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::seaweedfs::{Grant, Server, Tenancy, TenantChange};

use crate::{Failure, config, intact, s3, swept};

// --- [FIXTURES] ------------------------------------------------------------------------

const PAGE: &str = "https://shop.example";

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

    fn grant<'request>(&'request self, spec: &'request BucketSpec) -> Grant<'request> { Grant { key: AccessKey { id: &self.id, secret: &self.secret, session_token: None }, spec, .. } }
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

async fn stored(server: &Server, name: &str, key: &Key, s3: &aws_sdk_s3::Client) -> Result<(), Failure> {
    reconciled(server, name, Some(key.grant(&BucketSpec::default()))).await?;
    s3.put_object().bucket(name).key("report").body(ByteStream::from_static(b"kept")).send().await?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_tenant_cut_at_any_request_keeps_its_app_connected_and_opens_to_whom_it_states(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let server = administrator.server(&endpoint, &intact());
    let locked = BucketSpec { append_only: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let open = BucketSpec { public: true, origins: [PAGE.to_owned()].into(), ..locked.clone() };
    let changing = swept(fault, 4, async |line| {
        let (name, old, new, cut) = (unique(), Key::new(), Key::new(), administrator.server(&endpoint, line));
        let [before, after] = [old.client(&endpoint), new.client(&endpoint)];
        let readers = async || {
            let anonymous = reqwest::Client::new().get(format!("{endpoint}/{name}/report")).header("origin", PAGE).send().await?;
            let is_answered = anonymous.headers().get("access-control-allow-origin").is_some_and(|origin| origin == PAGE);
            Ok::<_, Failure>([reads(&before, &name).await, reads(&after, &name).await, anonymous.status().is_success(), is_answered])
        };
        stored(&server, &name, &old, &before).await?;
        assert_eq!(readers().await?, [true, false, false, false], "a bucket is private and answers no page until it is stated otherwise");
        let stages = [(Some(new.grant(&open)), [false, true, true, true]), (Some(Grant { former: Some(&new.id), ..old.grant(&locked) }), [true, true, false, false]), (None, [false; 4])];
        for (desired, holds) in stages {
            let ended = line.until_killed(reconciled(&cut, &name, desired)).await;
            let [by_old, by_new, ..] = readers().await?;
            assert!(desired.is_none() || by_old || by_new, "no key reads the bucket after {ended:?}");
            reconciled(&server, &name, desired).await.map_err(|failure| format!("{failure} after {ended:?}"))?;
            assert_eq!(readers().await?, holds, "whether the old key, the new key and everybody read, and a page of the origin is answered, after {ended:?}");
            assert_eq!(planned(&server, &name, desired).await?, [], "a further run changes nothing");
        }
        reconciled(&server, &name, Some(new.grant(&locked))).await?;
        assert_eq!(readers().await?, [false, true, false, false], "an app that returns finds its object again");
        let deleted = after.delete_object().bucket(&name).key("report").send().await;
        assert_eq!(deleted.err().and_then(|error| error.code().map(str::to_owned)).as_deref(), Some("AccessDenied"), "a locked bucket is append-only");
        Ok::<_, Failure>(())
    });
    changing.await
}

#[tokio::test]
async fn the_old_key_leaves_only_after_the_server_has_accepted_the_new_one() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(Store::Seaweedfs, &administrator.id, &administrator.secret)?;
    let server = administrator.server(&endpoint, &intact());
    let (name, old, new) = (unique(), Key::new(), Key::new());
    let [before, after] = [old.client(&endpoint), new.client(&endpoint)];
    stored(&server, &name, &old, &before).await?;
    let spec = BucketSpec::default();
    let desired = Some(new.grant(&spec));
    let mut unknown = planned(&server, &name, desired).await?;
    unknown.retain(|change| !matches!(change, TenantChange::CreateAccessKey(_)));
    let stopped = server.apply(&BTreeMap::from([(tenancy(&name), unknown)]), NonZero::<usize>::MIN).await.len();
    assert_eq!((stopped, reads(&before, &name).await), (1, true), "the server refuses the new key, so the run fails and the old key stays");
    reconciled(&server, &name, desired).await?;
    assert_eq!((reads(&before, &name).await, reads(&after, &name).await), (false, true), "the new key replaces the old one");
    Ok(())
}
