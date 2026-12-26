use core::{num::NonZero, time::Duration};
use std::{collections::BTreeMap, sync::Arc};

use aws_sdk_s3::{config::retry::RetryConfig, error::ProvideErrorMetadata, primitives::ByteStream};
use aws_types::SdkConfig;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::tenants::{Engine, Grant, Server, Tenancy, TenantChange, UserChange};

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

    fn server(&self, engine: Engine, endpoint: &str, line: &Arc<Line>) -> Server { Server::new(engine, &self.config(endpoint, line)) }

    fn grant<'request>(&'request self, spec: &'request BucketSpec) -> Grant<'request> { Grant { key: AccessKey { id: &self.id, secret: &self.secret, session_token: None }, spec, .. } }
}

fn tenancy(name: &str) -> Tenancy<'_> { Tenancy { user: name.split_once('.').map_or(name, |(_, user)| user), bucket: name } }

fn bucket_name() -> String { format!("files.app-{}", Uuid::new_v4().simple()) }

async fn plan_changes<'key>(server: &Server, name: &str, desired: Option<Grant<'key>>) -> Result<Vec<TenantChange<'key>>, Failure> {
    let observed = server.observe([tenancy(name)], NonZero::<usize>::MIN).await?.remove(&tenancy(name)).ok_or("the tenant was not observed")??;
    observed.plan(tenancy(name), desired).map_err(|refused| format!("{refused:?}").into())
}

async fn reconcile(server: &Server, name: &str, desired: Option<Grant<'_>>) -> Result<(), Failure> {
    let changes = BTreeMap::from([(tenancy(name), plan_changes(server, name, desired).await?)]);
    let stopped = server.apply(&changes, NonZero::<usize>::MIN).await.into_values().next();
    stopped.map_or(Ok(()), |(change, source)| Err(format!("{change:?}: {source:?}").into()))
}

async fn can_read_report(s3: &aws_sdk_s3::Client, bucket: &str) -> bool { s3.get_object().bucket(bucket).key("report").send().await.is_ok() }

async fn store_report(server: &Server, name: &str, key: &Key, s3: &aws_sdk_s3::Client) -> Result<(), Failure> {
    reconcile(server, name, Some(key.grant(&BucketSpec::default()))).await?;
    s3.put_object().bucket(name).key("report").body(ByteStream::from_static(b"kept")).send().await?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_tenant_cut_at_any_request_keeps_its_app_connected_and_opens_to_whom_it_states(
    #[values((Engine::Seaweedfs, Store::Seaweedfs), (Engine::Rustfs, Store::Rustfs))] (engine, kind): (Engine, Store),
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(kind, &administrator.id, &administrator.secret)?;
    let server = administrator.server(engine, &endpoint, &intact());
    let locked = BucketSpec { append_only: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let open = BucketSpec { public: true, origins: [PAGE.to_owned()].into(), ..locked.clone() };
    let changing = swept(fault, 4, async |line| {
        let (name, keys, cut) = (bucket_name(), [Key::new(), Key::new(), Key::new(), Key::new()], administrator.server(engine, &endpoint, line));
        let [first, second, third, last] = keys.each_ref();
        let [by_first, by_second, by_third, by_last] = keys.each_ref().map(|key| key.client(&endpoint));
        let readers = async |[before, after]: [&aws_sdk_s3::Client; 2]| {
            let anonymous = reqwest::Client::new().get(format!("{endpoint}/{name}/report")).header("origin", PAGE).send().await?;
            let is_answered = anonymous.headers().get("access-control-allow-origin").is_some_and(|origin| origin == PAGE);
            Ok::<_, Failure>([can_read_report(before, &name).await, can_read_report(after, &name).await, anonymous.status().is_success(), is_answered])
        };
        store_report(&server, &name, first, &by_first).await?;
        assert_eq!(readers([&by_first; 2]).await?, [true, true, false, false], "a bucket is private and answers no page until it is stated otherwise");
        let stages = [
            ([&by_first, &by_second], Some(second.grant(&open)), [false, true, true, true]),
            ([&by_second, &by_third], Some(Grant { former: Some(&second.id), ..third.grant(&locked) }), [true, true, false, false]),
            ([&by_second, &by_third], None, [false; 4]),
        ];
        for (clients @ [before, after], desired, holds) in stages {
            let ended = line.until_killed(reconcile(&cut, &name, desired)).await;
            assert!(desired.is_none() || can_read_report(before, &name).await || can_read_report(after, &name).await, "no key reads the bucket after {ended:?}");
            reconcile(&server, &name, desired).await.map_err(|failure| format!("{failure} after {ended:?}"))?;
            assert_eq!(readers(clients).await?, holds, "whether the old key, the new key and everybody read, and a page of the origin is answered, after {ended:?}");
            assert_eq!(plan_changes(&server, &name, desired).await?, [], "a further run changes nothing");
        }
        reconcile(&server, &name, Some(last.grant(&locked))).await?;
        assert_eq!(readers([&by_third, &by_last]).await?, [false, true, false, false], "an app that returns finds its object again");
        let deleted = by_last.delete_object().bucket(&name).key("report").send().await;
        assert_eq!(deleted.err().and_then(|error| error.code().map(str::to_owned)).as_deref(), Some("AccessDenied"), "a locked bucket is append-only");
        Ok::<_, Failure>(())
    });
    changing.await
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Store::Seaweedfs)]
#[case::rustfs(Engine::Rustfs, Store::Rustfs)]
#[tokio::test]
async fn the_old_key_leaves_only_after_the_server_has_accepted_the_new_one(#[case] engine: Engine, #[case] kind: Store) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = store(kind, &administrator.id, &administrator.secret)?;
    let server = administrator.server(engine, &endpoint, &intact());
    let (name, old, new) = (bucket_name(), Key::new(), Key::new());
    let before = old.client(&endpoint);
    store_report(&server, &name, &old, &before).await?;
    let spec = BucketSpec::default();
    let desired = Some(new.grant(&spec));
    let mut unknown = plan_changes(&server, &name, desired).await?;
    unknown.retain(|change| !matches!(change, TenantChange::ChangeUser(UserChange::CreateKey(_))));
    let stopped = server.apply(&BTreeMap::from([(tenancy(&name), unknown)]), NonZero::<usize>::MIN).await.len();
    assert_eq!((stopped, can_read_report(&before, &name).await), (1, true), "the server refuses the new key, so the run fails and the old key stays");
    let accepted = Key::new();
    reconcile(&server, &name, Some(accepted.grant(&spec))).await?;
    assert_eq!((can_read_report(&before, &name).await, can_read_report(&accepted.client(&endpoint), &name).await), (false, true), "the new key replaces the old one");
    Ok(())
}
