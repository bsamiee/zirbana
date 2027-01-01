use core::{error::Error, iter};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use http::StatusCode;
use itertools::Itertools;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_accounts::{ProviderError, Status};
use zirbana_accounts_tests::reply;
use zirbana_docker::{Namespace, Project};
use zirbana_object_storage::Engine;
use zirbana_object_storage::REGION;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::container::{ContainerError, ServerConfig};
use zirbana_object_storage::servers::{Access, Desired, Grant, Management, Server};

use crate::store::{Contents, Store};
use crate::{BUCKET, KEY, STORE, client};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: u64 = Server::LIMIT.as_secs();
const USER: &str = "shop";

// --- [FIXTURES] ------------------------------------------------------------------------

fn granted(bucket: &'static str, management: Option<Management>) -> Desired<'static> {
    Desired { buckets: management.map(|management| (bucket, management)).into_iter().collect(), users: [(USER, Some(Grant { bucket, key: KEY, .. }))].into() }
}

fn given_up() -> Desired<'static> { Desired { buckets: [(BUCKET, Management::Relinquish)].into(), ..Desired::default() } }

fn with_key(former: (&str, &'static str), refusal: fn(u64) -> Option<&'static str>) -> (Server, Arc<Mutex<BTreeMap<String, &'static str>>>) {
    const ADMINISTRATION: &str = "rustfs/admin/v3/";
    let (started, keys) = (Instant::now(), Arc::new(Mutex::new(BTreeMap::from([(former.0.to_owned(), former.1)]))));
    let stored = Arc::clone(&keys);
    let answer = client(move |request| {
        let (mut keys, place, query) = (stored.lock(), request.uri().path().trim_matches('/'), request.uri().query().unwrap_or_default());
        let (status, body) = match (request.method().is_safe(), place.strip_prefix(ADMINISTRATION), refusal(started.elapsed().as_secs())) {
            (true, Some("user-info"), _) => (StatusCode::OK, json!({ "policyName": USER }).to_string()),
            (true, Some("list-service-accounts"), _) => {
                let accounts = keys.iter().map(|(key, status)| json!({ "accessKey": key, "accountStatus": status })).collect::<Value>();
                (StatusCode::OK, json!({ "accounts": accounts }).to_string())
            }
            (true, Some(_), _) => (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>".to_owned()),
            (true, None, Some(code)) => (StatusCode::FORBIDDEN, format!("<Error><Code>{code}</Code></Error>")),
            (true, None, None) if place.is_empty() => (StatusCode::OK, "<ListAllMyBucketsResult><Buckets></Buckets></ListAllMyBucketsResult>".to_owned()),
            (true, None, None) => (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>".to_owned()),
            (false, change, _) => {
                keys.extend((change == Some("add-service-accounts")).then(|| (KEY.id.to_owned(), "on")));
                keys.retain(|key, _| query != format!("accessKey={key}"));
                (StatusCode::OK, String::new())
            }
        };
        Some(reply(status, body))
    });
    (Server::new(Engine::Rustfs, &KEY.config(STORE, REGION).http_client(answer).build()), keys)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [BUCKETS]

#[rstest]
#[case::missing_bucket_to_adopt(None, granted("missing", Some(Management::Adopt(BucketSpec::default()))), Status::Absent)]
#[case::writer_beside_an_unread_lock(Some("tagging"), granted(BUCKET, None), Status::Forbidden)]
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
#[case::new_key_the_server_learns_within_a_minute(Access::Write, ("former", "on"), |second: u64| (second < 60).then_some("InvalidAccessKeyId"), (None, 60), &["current on"])]
#[case::new_key_the_server_never_learns(Access::Write, ("former", "on"), |_: u64| Some("InvalidAccessKeyId"), (Some(Status::Unauthenticated), LIMIT), &["current on", "former on"])]
#[case::new_key_the_server_knows_with_another_secret(Access::Write, ("former", "on"), |_: u64| Some("SignatureDoesNotMatch"), (Some(Status::Forbidden), 0), &["current on", "former on"])]
#[case::key_that_somebody_switched_off(Access::Write, (KEY.id, "off"), |_: u64| None, (None, 0), &["current on"])]
#[case::revoked_key_the_server_takes_for_half_a_minute(Access::Revoked, ("former", "on"), |second: u64| (second >= 30).then_some("InvalidAccessKeyId"), (None, 30), &[])]
#[case::revoked_key_the_server_never_refuses(Access::Revoked, ("former", "on"), |_: u64| None, (Some(Status::Conflict), LIMIT), &[])]
#[tokio::test(start_paused = true)]
async fn a_change_of_keys_ends_once_the_server_has_learned_it(
    #[case] access: Access<'static>,
    #[case] former: (&str, &'static str),
    #[case] refusal: fn(u64) -> Option<&'static str>,
    #[case] want: (Option<Status>, u64),
    #[case] left: &[&str],
) {
    let ((server, keys), started) = (with_key(former, refusal), Instant::now());
    let changed = match access {
        Access::Revoked => server.converge(&Desired { users: [(USER, Some(Grant { bucket: BUCKET, access, key: KEY, .. }))].into(), ..Desired::default() }).await,
        _ => server.rotate(USER, BUCKET, KEY, None).await,
    };
    assert_eq!((changed.as_ref().err().map(ProviderError::status), started.elapsed().as_secs()), want, "only a key the server has yet to learn about is worth a wait: {changed:?}");
    assert!(keys.lock().iter().map(|(id, status)| format!("{id} {status}")).eq(left.iter().copied()), "{keys:?} are left");
}

// --- [CONFIGURATION]

#[rstest]
#[case::data_beside_its_volume("RUSTFS_VOLUMES", true)]
#[case::root_password_beside_its_file("RUSTFS_SECRET_KEY", true)]
#[case::domain_of_its_buckets("RUSTFS_SERVER_DOMAINS", false)]
fn a_setting_reaches_the_server_unless_the_configuration_writes_it_itself(#[case] name: &str, #[case] is_refused: bool) -> Result<(), Box<dyn Error>> {
    let encryption_key = SecretString::from("key");
    let config = ServerConfig { engine: Engine::Rustfs, encryption_key: &encryption_key, settings: [(name.to_owned(), "/other".to_owned())].into(), .. };
    let image = format!("docker.io/library/store@sha256:{}", "0".repeat(64)).parse()?;
    match config.container(&Project::new(Namespace::new("trial"), "shop"), "store", image, None) {
        Err(ContainerError::Configured(setting)) => assert_eq!((setting.as_str(), true), (name, is_refused)),
        written => assert_eq!((written?.body.0.env.into_iter().flatten().filter(|stated| *stated == format!("{name}=/other")).count(), false), (1, is_refused)),
    }
    Ok(())
}
