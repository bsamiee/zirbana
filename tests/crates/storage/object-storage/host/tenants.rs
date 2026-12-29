use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use aws_sdk_s3::types::{BucketLifecycleConfiguration, CompletedMultipartUpload, CompletedPart, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter};
use aws_sdk_s3::{config::retry::RetryConfig, error::ProvideErrorMetadata, primitives::ByteStream};
use aws_types::SdkConfig;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::Service;
use zirbana_faults::{Fault, Line};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::tenants::{Access, CREATE_ONLY, Engine, Grant, Server, Tenancy, TenantChange, UserChange};

use super::{Failure, config, intact, s3, swept};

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

fn code<T>(reply: Result<T, impl ProvideErrorMetadata>) -> Option<String> { reply.err()?.code().map(str::to_owned) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_tenant_cut_at_any_request_keeps_its_app_connected_and_opens_to_whom_it_states(
    #[case] engine: Engine,
    #[case] start: fn(&str, &str) -> io::Result<Service>,
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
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
            let confirmed = desired.map(|grant| TenantChange::ConfirmAccess(grant.key));
            assert_eq!(plan_changes(&server, &name, desired).await?, confirmed.into_iter().collect::<Vec<_>>(), "a further run changes nothing");
        }
        reconcile(&server, &name, Some(last.grant(&locked))).await?;
        assert_eq!(readers([&by_third, &by_last]).await?, [false, true, false, false], "an app that returns finds its object again");
        let deleted = by_last.delete_object().bucket(&name).key("report").send().await;
        assert_eq!(code(deleted).as_deref(), Some("AccessDenied"), "a locked bucket is append-only");
        Ok::<_, Failure>(())
    });
    changing.await
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn the_old_key_leaves_only_after_the_server_has_accepted_the_new_one(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let server = administrator.server(engine, &endpoint, &intact());
    let (name, old, new) = (bucket_name(), Key::new(), Key::new());
    let before = old.client(&endpoint);
    store_report(&server, &name, &old, &before).await?;
    let spec = BucketSpec::default();
    let desired = Some(new.grant(&spec));
    let other = Uuid::new_v4().simple().to_string();
    let with_other_secret = |change| match change {
        TenantChange::ChangeUser(UserChange::CreateKey(key)) => TenantChange::ChangeUser(UserChange::CreateKey(AccessKey { secret: &other, ..key })),
        change => change,
    };
    let mistaken = plan_changes(&server, &name, desired).await?.into_iter().map(with_other_secret).collect();
    let stopped = server.apply(&BTreeMap::from([(tenancy(&name), mistaken)]), NonZero::<usize>::MIN).await.len();
    assert_eq!((stopped, can_read_report(&before, &name).await), (1, true), "the server refuses the new key, so the run fails and the old key stays");
    let accepted = Key::new();
    reconcile(&server, &name, Some(accepted.grant(&spec))).await?;
    assert_eq!((can_read_report(&before, &name).await, can_read_report(&accepted.client(&endpoint), &name).await), (false, true), "the new key replaces the old one");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_key_that_was_refused_while_its_app_was_gone_works_once_the_app_is_back(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let (administrator, key, name) = (Key::new(), Key::new(), bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let (server, client) = (administrator.server(engine, &endpoint, &intact()), key.client(&endpoint));
    store_report(&server, &name, &key, &client).await?;
    reconcile(&server, &name, None).await?;
    assert_eq!(code(client.get_object().bucket(&name).key("report").send().await).as_deref(), Some("InvalidAccessKeyId"), "the key of an app that is gone");
    reconcile(&server, &name, Some(key.grant(&BucketSpec::default()))).await?;
    assert!(can_read_report(&client, &name).await, "the first request with the key that came back");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_tenant_reaches_the_objects_of_its_own_bucket_alone(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let server = administrator.server(engine, &endpoint, &intact());
    let ([own, foreign], [key, neighbor]) = ([bucket_name(), bucket_name()], [Key::new(), Key::new()]);
    let client = key.client(&endpoint);
    store_report(&server, &own, &key, &client).await?;
    store_report(&server, &foreign, &neighbor, &neighbor.client(&endpoint)).await?;
    let refused = [
        code(client.get_object().bucket(&foreign).key("report").send().await),
        code(client.put_object().bucket(&foreign).key("report").body(ByteStream::from_static(b"changed")).send().await),
        code(client.delete_bucket().bucket(&own).send().await),
    ];
    assert_eq!(refused.each_ref().map(Option::as_deref), [Some("AccessDenied"); 3], "a read and a write in another bucket, and the removal of its own");
    let intrusion = BTreeMap::from([(tenancy("intruder"), vec![TenantChange::ChangeUser(UserChange::Create)])]);
    let intruded = key.server(engine, &endpoint, &intact()).apply(&intrusion, NonZero::<usize>::MIN).await.into_values().map(|(_, error)| error.status()).collect::<Vec<_>>();
    assert_eq!(intruded, [Some(reqwest::StatusCode::FORBIDDEN)], "access to objects creates no user");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_rule_somebody_else_set_outlasts_the_expiration_of_a_tenant(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let (administrator, key, name) = (Key::new(), Key::new(), bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let (server, s3) = (administrator.server(engine, &endpoint, &intact()), administrator.client(&endpoint));
    let [former, next] = [11, 12].map(|days| BucketSpec { expiration_days: NonZero::new(days), ..BucketSpec::default() });
    let rules = async || Ok::<_, Failure>(s3.get_bucket_lifecycle_configuration().bucket(&name).send().await?.rules().to_vec());
    reconcile(&server, &name, Some(key.grant(&former))).await?;
    let archive = LifecycleRule::builder()
        .id("by-hand")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(91).build())
        .build()?;
    let beside = BucketLifecycleConfiguration::builder().set_rules(Some(rules().await?.into_iter().chain([archive]).collect())).build()?;
    s3.put_bucket_lifecycle_configuration().bucket(&name).lifecycle_configuration(beside).send().await?;
    for (desired, own) in [(None, None), (Some(key.grant(&next)), Some((String::new(), Some(12))))] {
        reconcile(&server, &name, desired).await?;
        let expiration = |rule: LifecycleRule| (rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(), rule.expiration().and_then(LifecycleExpiration::days));
        let held = rules().await?.into_iter().map(expiration).collect::<BTreeSet<_>>();
        assert_eq!(held, own.into_iter().chain([("archive/".to_owned(), Some(91))]).collect(), "what expires in the bucket");
    }
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_reader_beside_the_owner_changes_nothing_and_keeps_reading_once_the_owner_is_gone(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let ([administrator, owner, consumer], name) = ([Key::new(), Key::new(), Key::new()], bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let (server, spec) = (administrator.server(engine, &endpoint, &intact()), BucketSpec::default());
    store_report(&server, &name, &owner, &owner.client(&endpoint)).await?;
    let (reader, client) = (Tenancy { user: "consumer", bucket: &name }, consumer.client(&endpoint));
    let observed = server.observe([reader], NonZero::<usize>::MIN).await?.remove(&reader).ok_or("the reader was not observed")??;
    let grant = Grant { access: Access::Read, manage_bucket: false, ..consumer.grant(&spec) };
    let changes = BTreeMap::from([(reader, observed.plan(reader, Some(grant)).map_err(|refused| format!("{refused:?}"))?)]);
    assert_eq!(server.apply(&changes, NonZero::<usize>::MIN).await.len(), 0, "the reader joins the bucket of another user");
    let refused = [code(client.put_object().bucket(&name).key("report").body(ByteStream::from_static(b"changed")).send().await), code(client.delete_object().bucket(&name).key("report").send().await)];
    assert_eq!(refused.each_ref().map(Option::as_deref), [Some("AccessDenied"); 2], "a write and a deletion");
    reconcile(&server, &name, None).await?;
    let listed = client.list_objects_v2().bucket(&name).send().await?.key_count;
    assert_eq!((listed, can_read_report(&client, &name).await, can_read_report(&owner.client(&endpoint), &name).await), (Some(1), true, false), "the bucket outlives its owner");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs, None)]
#[case::rustfs(Engine::Rustfs, Service::rustfs, Some("AccessDenied"))]
#[tokio::test]
async fn a_locked_bucket_takes_new_keys_and_keeps_the_objects_it_has(
    #[case] engine: Engine,
    #[case] start: fn(&str, &str) -> io::Result<Service>,
    #[case] unconditional: Option<&str>,
) -> Result<(), Failure> {
    let (administrator, key, name) = (Key::new(), Key::new(), bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let (server, s3) = (administrator.server(engine, &endpoint, &intact()), key.client(&endpoint));
    reconcile(&server, &name, Some(key.grant(&BucketSpec { append_only: true, ..BucketSpec::default() }))).await?;
    let put = |object: &str| s3.put_object().bucket(&name).key(object).body(ByteStream::from_static(b"first"));
    let (_, create_only) = CREATE_ONLY;
    put("small").if_none_match(create_only).send().await?;
    let started = s3.create_multipart_upload().bucket(&name).key("large").send().await?.upload_id.ok_or("an open upload")?;
    let part = s3.upload_part().bucket(&name).key("large").upload_id(&started).part_number(1).body(ByteStream::from_static(b"first")).send().await?;
    let parts = CompletedMultipartUpload::builder().parts(CompletedPart::builder().part_number(1).set_e_tag(part.e_tag).build()).build();
    s3.complete_multipart_upload().bucket(&name).key("large").upload_id(&started).multipart_upload(parts).if_none_match(create_only).send().await?;
    for object in ["small", "large"] {
        assert_eq!(code(put(object).if_none_match(create_only).send().await).as_deref(), Some("PreconditionFailed"), "`{object}` is there already");
    }
    assert_eq!(code(put("unguarded").send().await).as_deref(), unconditional, "a write that could replace an object");
    Ok(())
}
