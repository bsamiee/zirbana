use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::types::{
    BucketCannedAcl, BucketLifecycleConfiguration, CompletedMultipartUpload, CompletedPart, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, ObjectCannedAcl, ObjectOwnership,
};
use aws_sdk_s3::{error::ProvideErrorMetadata, primitives::ByteStream};
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_accounts::{Refusal, Status};
use zirbana_faults::{Failpoint, Fault};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_object_storage::servers::{Access, CREATE_ONLY, Desired, Engine, Grant, Management};

use super::{Failure, Key, Started, swept};

// --- [VALUES] --------------------------------------------------------------------------

const PAGE: &str = "https://shop.example";

// --- [FIXTURES] ------------------------------------------------------------------------

fn bucket_name() -> String { format!("files.app-{}", Uuid::new_v4().simple()) }

fn user_of(bucket: &str) -> &str { bucket.split_once('.').map_or(bucket, |(_, user)| user) }

fn granted<'request>(bucket: &'request str, spec: &BucketSpec, grant: Grant<'request>) -> Desired<'request> {
    Desired { buckets: [(bucket, Management::Create(spec.clone()))].into(), users: [(user_of(bucket), Some(grant))].into() }
}

fn owned<'request>(bucket: &'request str, spec: &BucketSpec, key: &'request Key) -> Desired<'request> { granted(bucket, spec, Grant { bucket, key: key.access(), .. }) }

fn left(bucket: &str) -> Desired<'_> { Desired { buckets: [(bucket, Management::Relinquish)].into(), users: [(user_of(bucket), None)].into() } }

fn beside_peer<'request>(Desired { buckets, users }: Desired<'request>, bucket: &'request str, peer: &'request Key) -> Desired<'request> {
    Desired { buckets, users: users.into_iter().chain([("peer", Some(Grant { bucket, key: peer.access(), .. }))]).collect() }
}

async fn can_read_report(s3: &aws_sdk_s3::Client, bucket: &str) -> bool { s3.get_object().bucket(bucket).key("report").send().await.is_ok() }

async fn store_report(started: &Started, bucket: &str, spec: &BucketSpec, key: &Key) -> Result<(), Failure> {
    started.server.converge(&owned(bucket, spec, key)).await?;
    started.by(key).put_object().bucket(bucket).key("report").body(ByteStream::from_static(b"report")).send().await?;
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

async fn rights(s3: &aws_sdk_s3::Client, bucket: &str) -> Result<[bool; 3], Failure> {
    let (_, create_only) = CREATE_ONLY;
    let added = Uuid::new_v4().to_string();
    let answers = [
        code(s3.get_object().bucket(bucket).key("report").send().await),
        code(s3.put_object().bucket(bucket).key(&added).if_none_match(create_only).body(ByteStream::from_static(b"added")).send().await),
        code(s3.delete_object().bucket(bucket).key(&added).send().await),
    ];
    Ok(answers.try_map(|refusal| match refusal.as_deref() {
        None => Ok(true),
        Some("AccessDenied" | "InvalidAccessKeyId") => Ok(false),
        Some(other) => Err(io::Error::other(other)),
    })?)
}

async fn expirations(s3: &aws_sdk_s3::Client, bucket: &str) -> Result<BTreeSet<(String, i32)>, Failure> {
    let rules = s3.get_bucket_lifecycle_configuration().bucket(bucket).send().await?;
    let expiring = |rule: &LifecycleRule| Some((rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(), rule.expiration()?.days()?));
    Ok(rules.rules().iter().filter_map(expiring).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[rstest]
#[tokio::test]
async fn a_change_cut_at_any_request_keeps_its_app_connected_and_opens_to_whom_it_states(
    #[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Failure> {
    let started = Started::on(engine)?;
    let (server, s3) = (&started.server, started.s3());
    let private = BucketSpec { unfinished_upload_days: Some(BucketSpec::UNFINISHED_UPLOAD_DAYS), ..BucketSpec::default() };
    let locked = BucketSpec { versions: Versions::Locked, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let open = BucketSpec { public: true, origins: [PAGE.to_owned()].into(), ..locked.clone() };
    let filter = LifecycleRuleFilter::builder().prefix("archive/").build();
    let archive = LifecycleRule::builder().id("by-hand").status(ExpirationStatus::Enabled).filter(filter).expiration(LifecycleExpiration::builder().days(91).build()).build()?;
    let changing = swept(fault, 4, async |point| {
        let (name, keys, cut) = (bucket_name(), [Key::new(), Key::new(), Key::new()], started.behind(point));
        let [first, second, third] = keys.each_ref();
        let [by_first, by_second, by_third] = keys.each_ref().map(|key| started.by(key));
        let readers = async |[before, after]: [&aws_sdk_s3::Client; 2]| {
            let anonymous = reqwest::Client::new().get(format!("{}/{name}/report", started.endpoint)).header("origin", PAGE).send().await?;
            let is_answered = anonymous.headers().get("access-control-allow-origin").is_some_and(|origin| origin == PAGE);
            Ok::<_, Failure>([can_read_report(before, &name).await, can_read_report(after, &name).await, anonymous.status().is_success(), is_answered])
        };
        store_report(&started, &name, &private, first).await?;
        assert_eq!(readers([&by_first; 2]).await?, [true, true, false, false], "a new bucket is private and answers no page");
        assert!(server.plan(&owned(&name, &private, first)).await?.is_empty(), "the server shows a rule for unfinished uploads as it was written");
        let rules = s3.get_bucket_lifecycle_configuration().bucket(&name).send().await?.rules.unwrap_or_default().into_iter().chain([archive.clone()]);
        let beside = BucketLifecycleConfiguration::builder().set_rules(Some(rules.collect())).build()?;
        s3.put_bucket_lifecycle_configuration().bucket(&name).lifecycle_configuration(beside).send().await?;

        let stages = [
            ([&by_first, &by_second], owned(&name, &open, second), [false, true, true, true], Some(30)),
            ([&by_second, &by_third], granted(&name, &locked, Grant { bucket: &name, key: third.access(), former: Some(&second.id), .. }), [true, true, false, false], Some(30)),
            ([&by_second, &by_third], left(&name), [false; 4], None),
        ];
        for (clients @ [before, after], desired, holds, days) in stages {
            let ended = point.run(cut.converge(&desired)).await;
            let is_leaving = desired.users.values().all(Option::is_none);
            assert!(is_leaving || can_read_report(before, &name).await || can_read_report(after, &name).await, "no key reads the bucket after {ended:?}");
            server.converge(&desired).await.map_err(|failure| format!("{failure} after {ended:?}"))?;
            assert_eq!(readers(clients).await?, holds, "whether the old key, the new key and everybody read, and a page of the origin is answered, after {ended:?}");
            let expiring = days.map(|days| (String::new(), days)).into_iter().chain([("archive/".to_owned(), 91)]).collect();
            assert_eq!(expirations(s3, &name).await?, expiring, "what expires beside the rule of somebody else after {ended:?}");
            assert!(server.plan(&desired).await?.is_empty(), "a further run changes nothing after {ended:?}");
        }
        Ok::<_, Failure>(())
    });
    changing.await
}

#[rstest]
#[tokio::test]
async fn a_former_key_ends_once_the_next_one_has_listed_the_bucket(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let started = Started::on(engine)?;
    let server = &started.server;
    let (name, [old, blind, new]) = (bucket_name(), [Key::new(), Key::new(), Key::new()]);
    let user = user_of(&name);
    store_report(&started, &name, &BucketSpec::default(), &old).await?;
    let reading = Policy::from(vec![Statement { action: vec!["s3:GetObject".to_owned()], resource: vec![format!("arn:aws:s3:::{name}/*")], ..Statement::default() }]);
    let unlisted = granted(&name, &BucketSpec::default(), Grant { bucket: &name, access: Access::Policy(&reading), key: blind.access(), .. });
    let refused = server.converge(&unlisted).await.err().map(|error| error.status());
    assert_eq!(refused, Some(Status::Forbidden), "a key that cannot list its bucket was never seen to work");
    assert!(can_read_report(&started.by(&old), &name).await, "the former key stays until then");
    server.converge(&owned(&name, &BucketSpec::default(), &old)).await?;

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
        server.converge(&Desired { users: [(user, Some(Grant { bucket: &name, access: Access::Revoked, key: new.access(), .. }))].into(), ..Desired::default() }).await?;
        let reading = started.by(&new).get_object().bucket(&name).key("report").send().await;
        assert_eq!((code(reading).as_deref(), server.user(user).await?), (Some("InvalidAccessKeyId"), None), "after the {run} revocation");
    }
    Ok(())
}

// --- [ACCESS]

#[rstest]
#[tokio::test]
async fn everyone_reaches_a_bucket_as_far_as_its_owner_its_lock_and_their_grant_allow(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let (started, shared, other) = (Started::on(engine)?, bucket_name(), bucket_name());
    let (server, keys) = (&started.server, [(); 4].map(|()| Key::new()));
    let [owner, peer, reader, neighbor] = keys.each_ref();
    let [by_owner, by_peer, by_reader, by_neighbor] = keys.each_ref().map(|key| started.by(key));
    let locked = |days| BucketSpec { versions: Versions::Locked, expiration_days: NonZero::new(days), ..BucketSpec::default() };
    store_report(&started, &other, &BucketSpec::default(), neighbor).await?;
    server.converge(&beside_peer(owned(&shared, &locked(30), owner), &shared, peer)).await?;
    let (_, create_only) = CREATE_ONLY;
    by_peer.put_object().bucket(&shared).key("report").if_none_match(create_only).body(ByteStream::from_static(b"report")).send().await?;
    server.converge(&Desired { users: [("reader", Some(Grant { bucket: &shared, access: Access::Read, key: reader.access(), .. }))].into(), ..Desired::default() }).await?;

    let [locked_out, reading, adding] = [[false; 3], [true, false, false], [true, true, false]];
    for (who, s3, bucket, want) in [
        ("the owner of a lock", &by_owner, &shared, adding),
        ("a peer, which the lock of the owner binds", &by_peer, &shared, adding),
        ("a reader", &by_reader, &shared, reading),
        ("a neighbor in a bucket of others", &by_neighbor, &shared, locked_out),
        ("the owner in the bucket of its neighbor", &by_owner, &other, locked_out),
        ("a neighbor in its own bucket", &by_neighbor, &other, [true; 3]),
    ] {
        assert_eq!(rights(s3, bucket).await?, want, "whether {who} reads, adds and deletes");
    }
    assert_eq!(code(by_neighbor.delete_bucket().bucket(&other).send().await).as_deref(), Some("AccessDenied"), "an app deletes no bucket, also not its own");
    let intrusion = Desired { users: [("intruder", Some(Grant { bucket: &other, key: neighbor.access(), .. }))].into(), ..Desired::default() };
    let intruder = neighbor.server(engine, &started.endpoint, &Failpoint::off());
    let intruded = match intruder.plan(&intrusion).await {
        Ok(plan) => intruder.apply(plan).await.into_errors().map(|error| error.status()).collect(),
        Err(error) => vec![error.status()],
    };
    assert_eq!(intruded, [Status::Forbidden], "access to objects creates no user");

    if engine == Engine::Rustfs {
        attach_policy(started.s3(), user_of(&shared), "reader").await?;
    }
    for (desired, step) in [(owned(&shared, &locked(31), owner), "the settings change beside a user nobody states"), (left(&shared), "the owner leaves")] {
        let desired = beside_peer(desired, &shared, peer);
        server.converge(&desired).await?;
        assert!(server.plan(&desired).await?.is_empty(), "{step}");
    }
    assert_eq!([rights(&by_owner, &shared).await?, rights(&by_peer, &shared).await?], [locked_out, adding], "the lock outlasts its owner");
    assert!(can_read_report(&by_reader, &shared).await, "a reader stays after the owner");
    server.remove(&shared, ["peer"]).await?;
    assert_eq!(
        (server.storage().bucket_names().await?.contains(&shared), server.user("peer").await?, server.user("reader").await?.is_some()),
        (false, None, true),
        "the bucket goes, a user nobody named stays"
    );
    Ok(())
}

// --- [ADOPTED_BUCKETS]

#[tokio::test]
async fn an_adopted_bucket_is_read_by_whom_its_policy_admits_whatever_its_acls_say() -> Result<(), Failure> {
    let started = Started::on(Engine::Seaweedfs)?;
    let (Started { endpoint, server, .. }, s3, name) = (&started, started.s3(), bucket_name());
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
        server.converge(&desired).await?;
        assert_eq!((opened().await?, server.plan(&desired).await?.is_empty()), ([false, public, public], true), "adopted with `public: {public}`");
    }
    put("late").acl(ObjectCannedAcl::PublicRead).send().await?;
    Ok(())
}

// --- [LOCKED_BUCKETS]

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, None)]
#[case::rustfs(Engine::Rustfs, Some("AccessDenied"))]
#[tokio::test]
async fn a_locked_bucket_takes_new_keys_and_keeps_the_objects_it_has(#[case] engine: Engine, #[case] unconditional: Option<&str>) -> Result<(), Failure> {
    let started = Started::on(engine)?;
    let (key, name) = (Key::new(), bucket_name());
    let s3 = started.by(&key);
    started.server.converge(&owned(&name, &BucketSpec { versions: Versions::Locked, ..BucketSpec::default() }, &key)).await?;
    let put = |object: &str| s3.put_object().bucket(&name).key(object).body(ByteStream::from_static(b"first"));
    let (_, create_only) = CREATE_ONLY;
    put("small").if_none_match(create_only).send().await?;
    let large = s3.create_multipart_upload().bucket(&name).key("large").send().await?.upload_id.ok_or("an open upload")?;
    let part = s3.upload_part().bucket(&name).key("large").upload_id(&large).part_number(1).body(ByteStream::from_static(b"first")).send().await?;
    let parts = CompletedMultipartUpload::builder().parts(CompletedPart::builder().part_number(1).set_e_tag(part.e_tag).build()).build();
    s3.complete_multipart_upload().bucket(&name).key("large").upload_id(&large).multipart_upload(parts).if_none_match(create_only).send().await?;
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
