use core::time::Duration;
use core::{assert_matches, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use aws_sdk_s3::config::timeout::TimeoutConfig;
use http::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::reply;
use zirbana_object_storage::REGION;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::servers::{Desired, Engine, Grant, Management, Server};

use crate::documents::BucketStore;
use crate::{BUCKET, KEY, STORE, asked, client};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(70);
const ONE: NonZero<usize> = NonZero::<usize>::MIN;
const USER: &str = "shop";

// --- [FIXTURES] ------------------------------------------------------------------------

type Keys = Arc<Mutex<BTreeSet<String>>>;

fn with_former_key(refusal: fn(Duration) -> Option<&'static str>) -> (Server, Keys) {
    let (keys, started) = (Arc::new(Mutex::new(BTreeSet::from(["former".to_owned()]))), Instant::now());
    let stored = Arc::clone(&keys);
    let answer = client(move |request| {
        let (mut keys, administered) = (stored.lock(), request.uri().path().strip_prefix("/rustfs/admin/v3/"));
        Some(match (request.method(), administered) {
            (&Method::GET, None) => match (refusal(started.elapsed()), request.uri().path()) {
                (Some(code), _) => reply(StatusCode::FORBIDDEN, format!("<Error><Code>{code}</Code></Error>")),
                (None, "/") => reply(StatusCode::OK, "<ListAllMyBucketsResult><Buckets></Buckets></ListAllMyBucketsResult>"),
                (None, _) => reply(StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"),
            },
            (&Method::GET, Some("user-info")) => reply(StatusCode::OK, json!({ "policyName": USER }).to_string()),
            (&Method::GET, Some("list-service-accounts")) => {
                let accounts = keys.iter().map(|key| json!({ "accessKey": key, "accountStatus": "on" })).collect::<Value>();
                reply(StatusCode::OK, json!({ "accounts": accounts }).to_string())
            }
            (&Method::GET, Some(_)) => reply(StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>"),
            (_, administered) => {
                keys.extend(administered.filter(|name| *name == "add-service-accounts").map(|_| KEY.id.to_owned()));
                keys.retain(|key| asked(request, "accessKey") != Some(key.as_str()));
                reply(StatusCode::OK, "")
            }
        })
    });
    let limited = TimeoutConfig::builder().operation_timeout(LIMIT).build();
    (Server::new(Engine::Rustfs, &KEY.config(STORE, REGION).http_client(answer).timeout_config(limited).build()), keys)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [BUCKETS]

#[rstest]
#[case::user_of_a_missing_bucket("missing", None, Refusal::Absent)]
#[case::missing_bucket_to_adopt("missing", Some(Management::Adopt(BucketSpec::default())), Refusal::Absent)]
#[case::writer_beside_a_lock_nobody_could_read(BUCKET, None, Refusal::State("its settings were not read, and a lock among them limits who may write"))]
#[tokio::test]
async fn a_grant_the_bucket_rules_out_writes_nothing(#[case] bucket: &str, #[case] management: Option<Management>, #[case] want: Refusal) -> Result<(), ProviderError> {
    let store = BucketStore::default();
    store.refuse("tagging", StatusCode::FORBIDDEN, "AccessDenied");
    let desired = Desired { buckets: management.map(|management| (bucket, management)).into_iter().collect(), users: [(USER, Some(Grant { bucket, key: KEY, .. }))].into() };
    let server = store.server();
    let failures = server.apply(server.plan(&desired, ONE).await?, ONE).await;
    assert_eq!(failures.users.get(USER).and_then(ProviderError::refusal), Some(want), "{failures:?}");
    assert_eq!(store.documents(), BTreeMap::new(), "neither a bucket nor a user is written");
    Ok(())
}

#[rstest]
#[case::public_access("policy")]
#[case::expiry("lifecycle")]
#[case::origins("cors")]
#[tokio::test]
async fn a_bucket_is_given_up_once_all_it_loses_was_read(#[case] setting: &str) -> Result<(), ProviderError> {
    let (store, desired) = (BucketStore::default(), Desired { buckets: [(BUCKET, Management::Relinquish)].into(), ..Desired::default() });
    store.refuse(setting, StatusCode::FORBIDDEN, "AccessDenied");
    let server = store.server();
    let failures = server.apply(server.plan(&desired, ONE).await?, ONE).await;
    assert_matches!(failures.buckets.get(BUCKET).and_then(ProviderError::refusal), Some(Refusal::State(_)), "{failures:?}");
    assert_eq!(store.documents(), BTreeMap::new(), "changes beside an unread `{setting}`");
    Ok(())
}

#[tokio::test]
async fn a_bucket_whose_deletion_stops_halfway_is_closed_to_strangers() {
    let store = BucketStore::with_documents([("policy", json!({ "Statement": [{ "Effect": "Allow", "Principal": "*" }] }).to_string())]);
    store.refuse("list-type", StatusCode::FORBIDDEN, "AccessDenied");
    let removed = store.server().remove(BUCKET, iter::empty()).await;
    assert_eq!(removed.err().and_then(|error| error.status()), Some(StatusCode::FORBIDDEN), "nobody could list what the bucket holds");
    assert_eq!(store.documents(), BTreeMap::new(), "the policy that opened the bucket is gone first");
}

// --- [KEYS]

#[rstest]
#[case::unknown_for_a_minute(|elapsed: Duration| (elapsed < Duration::from_mins(1)).then_some("InvalidAccessKeyId"), None, Duration::from_mins(1), &["current"])]
#[case::never_known(|_: Duration| Some("InvalidAccessKeyId"), Some(StatusCode::UNAUTHORIZED), LIMIT, &["current", "former"])]
#[case::known_with_another_secret(|_: Duration| Some("SignatureDoesNotMatch"), Some(StatusCode::FORBIDDEN), Duration::ZERO, &["current", "former"])]
#[tokio::test(start_paused = true)]
async fn a_former_key_ends_once_the_server_knows_the_new_one(#[case] refusal: fn(Duration) -> Option<&'static str>, #[case] want: Option<StatusCode>, #[case] waited: Duration, #[case] left: &[&str]) {
    let ((server, keys), started) = (with_former_key(refusal), Instant::now());
    let rotated = server.rotate(USER, BUCKET, KEY, None).await;
    assert_eq!((rotated.is_err(), rotated.as_ref().err().and_then(ProviderError::status)), (want.is_some(), want), "{rotated:?}");
    assert_eq!(started.elapsed().as_secs(), waited.as_secs(), "only an unknown key is worth a wait, for as long as the caller states in place of 90 seconds");
    assert!(keys.lock().iter().eq(left), "{keys:?} are left");
}

#[rstest]
#[case::accepted_for_half_a_minute(|elapsed: Duration| (elapsed >= Duration::from_secs(30)).then_some("InvalidAccessKeyId"), None, Duration::from_secs(30))]
#[case::never_refused(|_: Duration| None, Some(Refusal::State("the server still accepts its former access key")), LIMIT)]
#[tokio::test(start_paused = true)]
async fn a_revoked_user_is_gone_once_the_server_refuses_its_key(#[case] refusal: fn(Duration) -> Option<&'static str>, #[case] want: Option<Refusal>, #[case] waited: Duration) {
    let ((server, keys), started) = (with_former_key(refusal), Instant::now());
    let revoked = server.revoke(USER, KEY).await;
    assert_eq!((revoked.is_err(), revoked.as_ref().err().and_then(ProviderError::refusal)), (want.is_some(), want), "{revoked:?}");
    assert_eq!((started.elapsed().as_secs(), keys.lock().first()), (waited.as_secs(), None), "how long the server took the key, and the keys that are left");
}
