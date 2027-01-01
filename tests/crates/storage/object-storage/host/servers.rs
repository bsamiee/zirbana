use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration};
use aws_sdk_s3::{error::ProvideErrorMetadata, primitives::ByteStream};
use rstest::rstest;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_accounts::Status;
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_faults::{Failpoint, Fault, sweep};
use zirbana_object_storage::Engine;
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_object_storage::servers::{Access, CREATE_ONLY, Desired, Grant, Management};
use zirbana_object_storage::transfers::{Condition, Upload, Uploaded};

use super::{Failure, Key, MULTIPART, Started};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn user_of(bucket: &str) -> &str { bucket.split_once('.').map_or(bucket, |(_, user)| user) }
fn code<T>(reply: Result<T, impl ProvideErrorMetadata>) -> Option<String> { reply.err()?.code().map(str::to_owned) }

async fn can_read_report(s3: &aws_sdk_s3::Client, bucket: &str) -> bool { s3.get_object().bucket(bucket).key("report").send().await.is_ok() }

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

async fn expirations(s3: &aws_sdk_s3::Client, bucket: &str) -> Result<BTreeSet<(String, i32, Option<i32>)>, Failure> {
    let rules = s3.get_bucket_lifecycle_configuration().bucket(bucket).send().await?;
    let expiring = |rule: &LifecycleRule| {
        let replaced = rule.noncurrent_version_expiration().and_then(NoncurrentVersionExpiration::noncurrent_days);
        Some((rule.filter().and_then(LifecycleRuleFilter::prefix).unwrap_or_default().to_owned(), rule.expiration()?.days()?, replaced))
    };
    Ok(rules.rules().iter().filter_map(expiring).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn bucket_name() -> String { format!("files.app-{}", Uuid::new_v4().simple()) }

fn granted<'request>(bucket: &'request str, spec: &BucketSpec, grant: Grant<'request>) -> Desired<'request> {
    Desired { buckets: [(bucket, Management::Create(spec.clone()))].into(), users: [(user_of(bucket), Some(grant))].into() }
}

fn owned<'request>(bucket: &'request str, spec: &BucketSpec, key: &'request Key) -> Desired<'request> { granted(bucket, spec, Grant { bucket, key: key.access(), .. }) }
fn left(bucket: &str) -> Desired<'_> { Desired { buckets: [(bucket, Management::Relinquish)].into(), users: [(user_of(bucket), None)].into() } }

fn beside_peer<'request>(Desired { buckets, users }: Desired<'request>, bucket: &'request str, peer: &'request Key) -> Desired<'request> {
    Desired { buckets, users: users.into_iter().chain([("peer", Some(Grant { bucket, key: peer.access(), .. }))]).collect() }
}

async fn store_report(started: &Started, bucket: &str, spec: &BucketSpec, key: &Key) -> Result<(), Failure> {
    started.server.converge(&owned(bucket, spec, key)).await?;
    started.by(key).put_object().bucket(bucket).key("report").body(ByteStream::from_static(b"report")).send().await?;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[rstest]
#[tokio::test]
async fn a_change_cut_at_any_request_keeps_its_app_connected_and_opens_to_whom_it_states(
    #[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Failure> {
    const PAGE: &str = "https://shop.example";
    let started = Started::on(engine)?;
    let (server, s3) = (&started.server, started.s3());
    let private = BucketSpec { unfinished_upload_days: Some(BucketSpec::UNFINISHED_UPLOAD_DAYS), ..BucketSpec::default() };
    let locked = BucketSpec { versions: Versions::Locked, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let open = BucketSpec { public: true, origins: [PAGE.to_owned()].into(), ..locked.clone() };
    let filter = LifecycleRuleFilter::builder().prefix("archive/").build();
    let archive = LifecycleRule::builder().id("by-hand").status(ExpirationStatus::Enabled).filter(filter).expiration(LifecycleExpiration::builder().days(91).build()).build()?;
    let changing = sweep(fault, 4, async |point| {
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
            let expiring = days.map(|days| (String::new(), days, Some(days))).into_iter().chain([("archive/".to_owned(), 91, None)]).collect();
            assert_eq!(expirations(s3, &name).await?, expiring, "what expires, with its former versions, beside the rule of somebody else after {ended:?}");
            assert!(server.plan(&desired).await?.is_empty(), "a further run changes nothing after {ended:?}");
        }
        Ok::<_, Failure>(())
    });
    Ok(changing.await?)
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

    server.converge(&Desired { users: [(user, Some(Grant { bucket: &name, access: Access::Revoked, key: new.access(), .. }))].into(), ..Desired::default() }).await?;
    let reading = started.by(&new).get_object().bucket(&name).key("report").send().await;
    assert_eq!((code(reading).as_deref(), server.user(user).await?), (Some("InvalidAccessKeyId"), None), "after its revocation");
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
    let unguarded = code(by_owner.put_object().bucket(&shared).key("unguarded").body(ByteStream::from_static(b"row")).send().await);
    assert_eq!(unguarded.as_deref(), (engine == Engine::Rustfs).then_some("AccessDenied"), "a write that could replace an object of a locked bucket");
    let (video, app) = (NamedTempFile::new()?, owner.server(engine, &started.endpoint, &Failpoint::off()));
    video.as_file().set_len(MULTIPART.try_into()?)?;
    for is_first in [true, false] {
        let uploaded = app.storage().object(&shared, "video").upload(video.path(), Upload { condition: Condition::Absent, ..Upload::default() }).await?;
        assert_eq!(uploaded != Uploaded::PreconditionFailed, is_first, "an app sends a large object in parts, and replaces none: {uploaded:?}");
    }
    app.storage().finished().await.map_err(|failure| format!("an app cannot end the upload that was refused: {failure}"))?;
    assert_eq!(by_owner.list_multipart_uploads().bucket(&shared).send().await?.uploads().len(), 0, "an app sees what it has left open, which is nothing");
    assert_eq!(code(by_neighbor.delete_bucket().bucket(&other).send().await).as_deref(), Some("AccessDenied"), "an app deletes no bucket, also not its own");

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
