use core::{assert_matches, error::Error, iter, ops::Range, time::Duration};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use aws_sdk_s3::config::timeout::TimeoutConfig;
use http::{Method, StatusCode};
use itertools::Itertools;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_accounts::{ProviderError, Status};
use zirbana_accounts_tests::reply;
use zirbana_docker::{Namespace, Project};
use zirbana_object_storage::REGION;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::container::{ContainerError, ServerConfig};
use zirbana_object_storage::servers::{Access, Desired, Engine, Grant, Management, Server};

use crate::store::{Contents, Store};
use crate::{BUCKET, KEY, STORE, asked, client};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: u64 = 70;
const USER: &str = "shop";

// --- [TYPES] ---------------------------------------------------------------------------

type Keys = Arc<Mutex<BTreeMap<String, &'static str>>>;

#[derive(Clone, Copy)]
enum Change {
    Rotation,
    Revocation,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn granted(bucket: &'static str, management: Option<Management>) -> Desired<'static> {
    Desired { buckets: management.map(|management| (bucket, management)).into_iter().collect(), users: [(USER, Some(Grant { bucket, key: KEY, .. }))].into() }
}

fn given_up() -> Desired<'static> { Desired { buckets: [(BUCKET, Management::Relinquish)].into(), ..Desired::default() } }

fn with_key((former, status): (&str, &'static str), refused: Option<(&'static str, Range<u64>)>) -> (Server, Keys) {
    let (keys, started) = (Arc::new(Mutex::new(BTreeMap::from([(former.to_owned(), status)]))), Instant::now());
    let stored = Arc::clone(&keys);
    let answer = client(move |request| {
        let (mut keys, administered) = (stored.lock(), request.uri().path().strip_prefix("/rustfs/admin/v3/"));
        Some(match (request.method(), administered) {
            (&Method::GET, None) => match (refused.as_ref().filter(|(_, seconds)| seconds.contains(&started.elapsed().as_secs())), request.uri().path()) {
                (Some((code, _)), _) => reply(StatusCode::FORBIDDEN, format!("<Error><Code>{code}</Code></Error>")),
                (None, "/") => reply(StatusCode::OK, "<ListAllMyBucketsResult><Buckets></Buckets></ListAllMyBucketsResult>"),
                (None, _) => reply(StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"),
            },
            (&Method::GET, Some("user-info")) => reply(StatusCode::OK, json!({ "policyName": USER }).to_string()),
            (&Method::GET, Some("list-service-accounts")) => {
                let accounts = keys.iter().map(|(key, status)| json!({ "accessKey": key, "accountStatus": status })).collect::<Value>();
                reply(StatusCode::OK, json!({ "accounts": accounts }).to_string())
            }
            (&Method::GET, Some(_)) => reply(StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>"),
            (_, administered) => {
                keys.extend(administered.filter(|name| *name == "add-service-accounts").map(|_| (KEY.id.to_owned(), "on")));
                keys.retain(|key, _| asked(request, "accessKey") != Some(key.as_str()));
                reply(StatusCode::OK, "")
            }
        })
    });
    let limited = TimeoutConfig::builder().operation_timeout(Duration::from_secs(LIMIT)).build();
    (Server::new(Engine::Rustfs, &KEY.config(STORE, REGION).http_client(answer).timeout_config(limited).build()), keys)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [BUCKETS]

#[rstest]
#[case::user_of_a_missing_bucket(None, granted("missing", None), Status::Absent)]
#[case::missing_bucket_to_adopt(None, granted("missing", Some(Management::Adopt(BucketSpec::default()))), Status::Absent)]
#[case::writer_beside_an_unread_lock(Some("tagging"), granted(BUCKET, None), Status::Conflict)]
#[case::bucket_to_give_up_with_unread_public_access(Some("policy"), given_up(), Status::Conflict)]
#[case::bucket_to_give_up_with_an_unread_expiry(Some("lifecycle"), given_up(), Status::Conflict)]
#[case::bucket_to_give_up_with_unread_origins(Some("cors"), given_up(), Status::Conflict)]
#[tokio::test]
async fn a_change_that_rests_on_what_is_missing_or_unread_writes_nothing(#[case] unread: Option<&'static str>, #[case] desired: Desired<'static>, #[case] want: Status) -> Result<(), ProviderError> {
    let store = Store::from(Contents { unread: unread.into_iter().collect(), ..Contents::default() });
    let server = store.server();
    let failures = server.apply(server.plan(&desired).await?).await;
    assert_eq!(failures.into_errors().map(|error| error.status()).all_equal_value(), Ok(want), "what the caller hears");
    assert_eq!(store.settings(), BTreeMap::new(), "neither a bucket nor a user is written");
    Ok(())
}

#[tokio::test]
async fn a_bucket_whose_deletion_stops_halfway_is_closed_to_strangers() {
    let policy = json!({ "Statement": [{ "Effect": "Allow", "Principal": "*" }] }).to_string();
    let store = Store::from(Contents { settings: [("policy".to_owned(), policy)].into(), unread: ["list-type"].into(), ..Contents::default() });
    let removed = store.server().remove(BUCKET, iter::empty()).await;
    assert_eq!(removed.err().map(|error| error.status()), Some(Status::Forbidden), "nobody could list what the bucket holds");
    assert_eq!(store.settings(), BTreeMap::new(), "the policy that opened the bucket is gone first");
}

// --- [KEYS]

#[rstest]
#[case::new_key_the_server_learns_within_a_minute(Change::Rotation, ("former", "on"), Some(("InvalidAccessKeyId", 0..60)), (None, 60), &["current on"])]
#[case::new_key_the_server_never_learns(Change::Rotation, ("former", "on"), Some(("InvalidAccessKeyId", 0..u64::MAX)), (Some(Status::Unauthenticated), LIMIT), &["current on", "former on"])]
#[case::new_key_the_server_knows_with_another_secret(Change::Rotation, ("former", "on"), Some(("SignatureDoesNotMatch", 0..u64::MAX)), (Some(Status::Forbidden), 0), &["current on", "former on"])]
#[case::key_that_somebody_switched_off(Change::Rotation, (KEY.id, "off"), None, (None, 0), &["current on"])]
#[case::revoked_key_the_server_takes_for_half_a_minute(Change::Revocation, ("former", "on"), Some(("InvalidAccessKeyId", 30..u64::MAX)), (None, 30), &[])]
#[case::revoked_key_the_server_never_refuses(Change::Revocation, ("former", "on"), None, (Some(Status::Conflict), LIMIT), &[])]
#[tokio::test(start_paused = true)]
async fn a_change_of_keys_ends_once_the_server_has_learned_it(
    #[case] change: Change,
    #[case] key: (&str, &'static str),
    #[case] refused: Option<(&'static str, Range<u64>)>,
    #[case] want: (Option<Status>, u64),
    #[case] left: &[&str],
) {
    let ((server, keys), started) = (with_key(key, refused), Instant::now());
    let changed = match change {
        Change::Rotation => server.rotate(USER, BUCKET, KEY, None).await,
        Change::Revocation => server.converge(&Desired { users: [(USER, Some(Grant { bucket: BUCKET, access: Access::Revoked, key: KEY, .. }))].into(), ..Desired::default() }).await,
    };
    assert_eq!((changed.as_ref().err().map(ProviderError::status), started.elapsed().as_secs()), want, "only a key the server has yet to learn about is worth a wait: {changed:?}");
    assert!(keys.lock().iter().map(|(id, status)| format!("{id} {status}")).eq(left.iter().copied()), "{keys:?} are left");
}

// --- [CONFIGURATION]

#[rstest]
#[case::data_beside_its_volume(Engine::Seaweedfs, "dir")]
#[case::data_beside_its_volume(Engine::Rustfs, "RUSTFS_VOLUMES")]
#[case::root_password_beside_its_file(Engine::Rustfs, "RUSTFS_SECRET_KEY")]
fn a_setting_the_configuration_writes_itself_is_refused_by_its_name(#[case] engine: Engine, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    let encryption_key = SecretString::from("key");
    let config = ServerConfig { engine, encryption_key: &encryption_key, settings: [(name.to_owned(), "7".to_owned())].into(), .. };
    let image = format!("docker.io/library/store@sha256:{}", "0".repeat(64)).parse()?;
    let refused = config.container(&Project::new(Namespace::new("trial"), "shop"), "store", image, None);
    assert_matches!(refused, Err(ContainerError::Configured(setting)) if setting == name);
    Ok(())
}
