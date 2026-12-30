use core::{num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::types::{
    BucketCannedAcl, BucketLifecycleConfiguration, CompletedMultipartUpload, CompletedPart, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, ObjectCannedAcl, ObjectOwnership,
};
use aws_sdk_s3::{config::retry::RetryConfig, error::ProvideErrorMetadata, primitives::ByteStream};
use aws_types::SdkConfig;
use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Refusal, aws_sdk::AccessKey};
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_object_storage::servers::{Access, CREATE_ONLY, Desired, Engine, Grant, Management, Server};

use super::{Failure, config, intact, s3, swept};

// --- [FIXTURES] ------------------------------------------------------------------------

const ONE: NonZero<usize> = NonZero::<usize>::MIN;

const PAGE: &str = "https://shop.example";

struct Key {
    id: String,
    secret: String,
}

impl Key {
    fn new() -> Self { Self { id: Uuid::new_v4().simple().to_string(), secret: Uuid::new_v4().simple().to_string() } }

    fn access(&self) -> AccessKey<'_> { AccessKey { id: &self.id, secret: &self.secret, session_token: None } }

    fn config(&self, endpoint: &str, point: &Arc<Failpoint>) -> SdkConfig {
        let retries = RetryConfig::standard().with_initial_backoff(Duration::from_millis(10));
        config(endpoint, &self.id, &self.secret, point).retry_config(retries).build()
    }

    fn client(&self, endpoint: &str) -> aws_sdk_s3::Client { aws_sdk_s3::Client::from_conf(s3(&self.config(endpoint, &intact())).build()) }

    fn server(&self, engine: Engine, endpoint: &str, point: &Arc<Failpoint>) -> Server { Server::new(engine, &self.config(endpoint, point)) }
}

fn bucket_name() -> String { format!("files.app-{}", Uuid::new_v4().simple()) }

fn user_of(bucket: &str) -> &str { bucket.split_once('.').map_or(bucket, |(_, user)| user) }

fn granted<'request>(bucket: &'request str, spec: &BucketSpec, grant: Grant<'request>) -> Desired<'request> {
    Desired { buckets: [(bucket, Management::Create(spec.clone()))].into(), users: [(user_of(bucket), Some(grant))].into() }
}

fn owned<'request>(bucket: &'request str, spec: &BucketSpec, key: &'request Key) -> Desired<'request> { granted(bucket, spec, Grant { bucket, key: key.access(), .. }) }

fn left(bucket: &str) -> Desired<'_> { Desired { buckets: [(bucket, Management::Relinquish)].into(), users: [(user_of(bucket), None)].into() } }

async fn reconcile(server: &Server, desired: &Desired<'_>) -> Result<(), Failure> {
    let refused = server.apply(server.plan(desired, ONE).await?, ONE).await.into_errors().next();
    refused.map_or(Ok(()), |error| Err(error.into()))
}

async fn is_settled(server: &Server, desired: &Desired<'_>) -> Result<bool, Failure> { Ok(server.plan(desired, ONE).await?.is_empty()) }

async fn can_read_report(s3: &aws_sdk_s3::Client, bucket: &str) -> bool { s3.get_object().bucket(bucket).key("report").send().await.is_ok() }

async fn store_report(server: &Server, name: &str, key: &Key, s3: &aws_sdk_s3::Client) -> Result<(), Failure> {
    reconcile(server, &owned(name, &BucketSpec::default(), key)).await?;
    s3.put_object().bucket(name).key("report").body(ByteStream::from_static(b"report")).send().await?;
    Ok(())
}

async fn attach_policy(administrator: &aws_sdk_s3::Client, policy: &str, user: &str) -> Result<(), Failure> {
    let query = format!("policyName={policy}&userOrGroup={user}&isGroup=false");
    let request = administrator.put_object().bucket("rustfs").key("admin/v3/set-user-or-group-policy").customize().map_request(move |mut request| {
        let path = request.uri().split_once('?').map_or(request.uri(), |(path, _)| path).to_owned();
        request.set_uri(format!("{path}?{query}")).map(|()| request)
    });
    request.send().await?;
    Ok(())
}

fn code<T>(reply: Result<T, impl ProvideErrorMetadata>) -> Option<String> { reply.err()?.code().map(str::to_owned) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [USERS]

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_change_cut_at_any_request_keeps_its_app_connected_and_opens_to_whom_it_states(
    #[case] engine: Engine,
    #[case] start: fn(&str, &str) -> io::Result<Service>,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let server = administrator.server(engine, &endpoint, &intact());
    let locked = BucketSpec { versions: Versions::Locked, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let open = BucketSpec { public: true, origins: [PAGE.to_owned()].into(), ..locked.clone() };
    let changing = swept(fault, 4, async |point| {
        let (name, keys, cut) = (bucket_name(), [Key::new(), Key::new(), Key::new()], administrator.server(engine, &endpoint, point));
        let [first, second, third] = keys.each_ref();
        let [by_first, by_second, by_third] = keys.each_ref().map(|key| key.client(&endpoint));
        let readers = async |[before, after]: [&aws_sdk_s3::Client; 2]| {
            let anonymous = reqwest::Client::new().get(format!("{endpoint}/{name}/report")).header("origin", PAGE).send().await?;
            let is_answered = anonymous.headers().get("access-control-allow-origin").is_some_and(|origin| origin == PAGE);
            Ok::<_, Failure>([can_read_report(before, &name).await, can_read_report(after, &name).await, anonymous.status().is_success(), is_answered])
        };
        store_report(&server, &name, first, &by_first).await?;
        assert_eq!(readers([&by_first; 2]).await?, [true, true, false, false], "a new bucket is private and answers no page");
        let stages = [
            ([&by_first, &by_second], owned(&name, &open, second), [false, true, true, true]),
            ([&by_second, &by_third], granted(&name, &locked, Grant { bucket: &name, key: third.access(), former: Some(&second.id), .. }), [true, true, false, false]),
            ([&by_second, &by_third], left(&name), [false; 4]),
        ];
        for (clients @ [before, after], desired, holds) in stages {
            let ended = point.run(reconcile(&cut, &desired)).await;
            let is_leaving = desired.users.values().all(Option::is_none);
            assert!(is_leaving || can_read_report(before, &name).await || can_read_report(after, &name).await, "no key reads the bucket after {ended:?}");
            reconcile(&server, &desired).await.map_err(|failure| format!("{failure} after {ended:?}"))?;
            assert_eq!(readers(clients).await?, holds, "whether the old key, the new key and everybody read, and a page of the origin is answered, after {ended:?}");
            assert!(is_settled(&server, &desired).await?, "a further run changes nothing after {ended:?}");
        }
        Ok::<_, Failure>(())
    });
    changing.await
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_former_key_ends_once_the_next_one_has_listed_the_bucket(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let server = administrator.server(engine, &endpoint, &intact());
    let (name, [old, blind, new]) = (bucket_name(), [Key::new(), Key::new(), Key::new()]);
    let user = user_of(&name);
    store_report(&server, &name, &old, &old.client(&endpoint)).await?;
    let reading = json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": ["s3:GetObject"], "Resource": [format!("arn:aws:s3:::{name}/*")] }] });
    let unlisted = granted(&name, &BucketSpec::default(), Grant { bucket: &name, access: Access::Policy(&reading), key: blind.access(), .. });
    assert!(reconcile(&server, &unlisted).await.is_err(), "a key that cannot list its bucket was never seen to work");
    assert!(can_read_report(&old.client(&endpoint), &name).await, "the former key stays until then");
    reconcile(&server, &owned(&name, &BucketSpec::default(), &old)).await?;

    server.rotate(user, &name, new.access(), Some(&old.id)).await?;
    let keys = async || Ok::<_, Failure>(server.user(user).await?.ok_or("the user is gone")?.keys);
    assert_eq!(keys().await?, [&old, &new].map(|key| (key.id.clone(), StatusType::Active)).into(), "both keys work while the app moves");
    for former in [None, Some(new.id.as_str())] {
        server.rotate(user, &name, new.access(), former).await?;
        assert_eq!(keys().await?, [(new.id.clone(), StatusType::Active)].into(), "the key in use is the only one, with {former:?} beside it");
    }
    let refused = server.rotate("nobody", &name, new.access(), None).await.err();
    assert_eq!(refused.and_then(|error| error.refusal()), Some(Refusal::Absent), "a user that does not exist gets no key");

    for run in ["first", "second"] {
        server.revoke(user, new.access()).await?;
        let reading = new.client(&endpoint).get_object().bucket(&name).key("report").send().await;
        assert_eq!((code(reading).as_deref(), server.user(user).await?), (Some("InvalidAccessKeyId"), None), "after the {run} revocation");
    }
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_user_reaches_the_objects_of_its_own_bucket_alone(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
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
    let intrusion = Desired { users: [("intruder", Some(Grant { bucket: &own, key: key.access(), .. }))].into(), ..Desired::default() };
    let intruder = key.server(engine, &endpoint, &intact());
    let intruded = match intruder.plan(&intrusion, ONE).await {
        Ok(plan) => intruder.apply(plan, ONE).await.into_errors().map(|error| error.status()).collect(),
        Err(error) => vec![error.status()],
    };
    assert_eq!(intruded, [Some(reqwest::StatusCode::FORBIDDEN)], "access to objects creates no user");
    Ok(())
}

// --- [ADOPTED_BUCKETS]

#[tokio::test]
async fn an_adopted_bucket_is_read_by_whom_its_policy_admits_whatever_its_acls_say() -> Result<(), Failure> {
    let administrator = Key::new();
    let endpoint = Service::seaweedfs(&administrator.id, &administrator.secret)?.url();
    let (server, s3, name) = (administrator.server(Engine::Seaweedfs, &endpoint, &intact()), administrator.client(&endpoint), bucket_name());
    s3.create_bucket().bucket(&name).object_ownership(ObjectOwnership::ObjectWriter).acl(BucketCannedAcl::PublicRead).send().await?;
    let put = |object: &str| s3.put_object().bucket(&name).key(object).body(ByteStream::from_static(b"report"));
    put("private").send().await?;
    put("public").acl(ObjectCannedAcl::PublicRead).send().await?;
    let opened = async || {
        let is_answered = async |target: &str| Ok::<_, Failure>(reqwest::Client::new().get(format!("{endpoint}/{name}{target}")).send().await?.status().is_success());
        Ok::<_, Failure>([is_answered("?list-type=2").await?, is_answered("/public").await?, is_answered("/private").await?])
    };
    assert_eq!(opened().await?, [true, true, false], "the ACL of a bucket nobody manages opens its keys, and that of an object its contents");
    for public in [false, true, false] {
        let desired = Desired { buckets: [(name.as_str(), Management::Adopt(BucketSpec { public, ..BucketSpec::default() }))].into(), ..Desired::default() };
        reconcile(&server, &desired).await?;
        assert_eq!((opened().await?, is_settled(&server, &desired).await?), ([false, public, public], true), "adopted with `public: {public}`");
    }
    put("late").acl(ObjectCannedAcl::PublicRead).send().await?;
    Ok(())
}

// --- [SHARED_BUCKETS]

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn two_apps_and_a_stranger_share_a_bucket_whose_owner_changes_and_leaves(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let ([administrator, owner, peer, stranger], name) = ([Key::new(), Key::new(), Key::new(), Key::new()], bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let server = administrator.server(engine, &endpoint, &intact());
    let [by_owner, by_peer, by_stranger] = [&owner, &peer, &stranger].map(|key| key.client(&endpoint));
    let shared = |days| {
        let spec = BucketSpec { versions: Versions::Locked, expiration_days: NonZero::new(days), ..BucketSpec::default() };
        let mut desired = owned(&name, &spec, &owner);
        desired.users.insert("peer", Some(Grant { bucket: &name, key: peer.access(), .. }));
        desired
    };
    reconcile(&server, &shared(30)).await?;
    let (header, condition) = CREATE_ONLY;
    by_peer.put_object().bucket(&name).key("report").if_none_match(condition).body(ByteStream::from_static(b"report")).send().await.map_err(|error| format!("{header}: {error:?}"))?;
    assert!(can_read_report(&by_owner, &name).await, "each app reads what the other wrote");
    let deleted = code(by_peer.delete_object().bucket(&name).key("report").send().await);
    assert_eq!(deleted.as_deref(), Some("AccessDenied"), "the lock of the owner binds the other app");

    let outside = Desired { users: [("stranger", Some(Grant { bucket: &name, access: Access::Read, key: stranger.access(), .. }))].into(), ..Desired::default() };
    reconcile(&server, &outside).await?;
    if engine == Engine::Rustfs {
        attach_policy(server.storage().s3(), user_of(&name), "stranger").await?;
    }
    reconcile(&server, &shared(31)).await?;
    assert!(is_settled(&server, &shared(31)).await?, "the settings of the bucket change beside the stranger");

    let mut leaving = left(&name);
    leaving.users.insert("peer", Some(Grant { bucket: &name, key: peer.access(), .. }));
    reconcile(&server, &leaving).await?;
    assert!(is_settled(&server, &leaving).await?, "the owner is gone");
    let reading = [can_read_report(&by_owner, &name).await, can_read_report(&by_peer, &name).await, can_read_report(&by_stranger, &name).await];
    assert_eq!(reading, [false, true, true], "who reads the bucket its owner left");
    let deleted = code(by_peer.delete_object().bucket(&name).key("report").send().await);
    assert_eq!(deleted.as_deref(), Some("AccessDenied"), "the lock outlasts its owner");

    server.remove(&name, ["peer"]).await?;
    assert_eq!(
        (server.storage().bucket_names().await?.contains(&name), server.user("peer").await?, server.user("stranger").await?.is_some()),
        (false, None, true),
        "the bucket goes, the stranger stays"
    );
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_reader_beside_the_owner_changes_nothing_and_keeps_reading_once_the_owner_is_gone(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let ([administrator, owner, consumer], name) = ([Key::new(), Key::new(), Key::new()], bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let server = administrator.server(engine, &endpoint, &intact());
    store_report(&server, &name, &owner, &owner.client(&endpoint)).await?;
    let client = consumer.client(&endpoint);
    let reading = Desired { users: [("consumer", Some(Grant { bucket: &name, access: Access::Read, key: consumer.access(), .. }))].into(), ..Desired::default() };
    reconcile(&server, &reading).await?;
    let refused = [code(client.put_object().bucket(&name).key("report").body(ByteStream::from_static(b"changed")).send().await), code(client.delete_object().bucket(&name).key("report").send().await)];
    assert_eq!(refused.each_ref().map(Option::as_deref), [Some("AccessDenied"); 2], "a write and a deletion");
    reconcile(&server, &left(&name)).await?;
    let listed = client.list_objects_v2().bucket(&name).send().await?.key_count;
    assert_eq!((listed, can_read_report(&client, &name).await, can_read_report(&owner.client(&endpoint), &name).await), (Some(1), true, false), "the bucket outlives its owner");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_rule_somebody_else_set_outlasts_the_expiration_of_a_bucket(#[case] engine: Engine, #[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Failure> {
    let (administrator, key, name) = (Key::new(), Key::new(), bucket_name());
    let endpoint = start(&administrator.id, &administrator.secret)?.url();
    let (server, s3) = (administrator.server(engine, &endpoint, &intact()), administrator.client(&endpoint));
    let [former, next] = [11, 12].map(|days| BucketSpec { expiration_days: NonZero::new(days), ..BucketSpec::default() });
    let rules = async || Ok::<_, Failure>(s3.get_bucket_lifecycle_configuration().bucket(&name).send().await?.rules().to_vec());
    reconcile(&server, &owned(&name, &former, &key)).await?;
    let archive = LifecycleRule::builder()
        .id("by-hand")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(91).build())
        .build()?;
    let beside = BucketLifecycleConfiguration::builder().set_rules(Some(rules().await?.into_iter().chain([archive]).collect())).build()?;
    s3.put_bucket_lifecycle_configuration().bucket(&name).lifecycle_configuration(beside).send().await?;
    for (desired, own) in [(left(&name), None), (owned(&name, &next, &key), Some((String::new(), Some(12))))] {
        reconcile(&server, &desired).await?;
        let expiration = |rule: LifecycleRule| (rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(), rule.expiration().and_then(LifecycleExpiration::days));
        let expirations = rules().await?.into_iter().map(expiration).collect::<BTreeSet<_>>();
        assert_eq!(expirations, own.into_iter().chain([("archive/".to_owned(), Some(91))]).collect(), "what expires in the bucket");
    }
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
    reconcile(&server, &owned(&name, &BucketSpec { versions: Versions::Locked, ..BucketSpec::default() }, &key)).await?;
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
    let copy = || s3.copy_object().bucket(&name).key("small").copy_source(format!("{name}/large"));
    let guarded = copy().customize().mutate_request(move |request| drop(request.headers_mut().insert("if-none-match", create_only))).send().await;
    assert_eq!(code(guarded).as_deref(), Some("PreconditionFailed"), "a copy onto an object that is there");
    assert_eq!(code(copy().send().await).as_deref(), unconditional, "a copy that could replace an object");

    let upload = s3.create_multipart_upload().bucket(&name).key("dropped").send().await?.upload_id.ok_or("an open upload")?;
    s3.upload_part().bucket(&name).key("dropped").upload_id(&upload).part_number(1).body(ByteStream::from_static(b"first")).send().await?;
    let parts = s3.list_parts().bucket(&name).key("dropped").upload_id(&upload).send().await?.parts.unwrap_or_default().len();
    s3.abort_multipart_upload().bucket(&name).key("dropped").upload_id(&upload).send().await?;
    let open = s3.list_multipart_uploads().bucket(&name).send().await?.uploads.unwrap_or_default().len();
    assert_eq!((parts, open), (1, 0), "an app sees the parts of its upload and gives it up");
    Ok(())
}
