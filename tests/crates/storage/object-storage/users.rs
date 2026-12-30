use core::time::Duration;
use core::{iter, num::NonZero};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use aws_sdk_s3::config::{BehaviorVersion, Region, SharedCredentialsProvider, timeout::TimeoutConfig};
use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_types::SdkConfig;
use http::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_accounts::{ProviderError, Refusal, aws_sdk::AccessKey, http::parse};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::servers::{Access, CREATE_ONLY, Desired, Engine, Failures, Grant, Management, Plan, Server};

// --- [VALUES] --------------------------------------------------------------------------

const ONE: NonZero<usize> = NonZero::<usize>::MIN;

const STORE: &str = "http://store.example";
const BUCKET: &str = "media";
const USER: &str = "shop";
const KEY: AccessKey<'static> = AccessKey { id: "current", secret: "secret", session_token: None };
const CURRENT: &[(&str, &str)] = &[("current", "on")];

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Media {
    Missing,
    Uncreatable,
    Open,
    Locked,
    LockedByObjectLock,
    Unread,
}

#[derive(Debug, Clone, Copy)]
struct Refusing {
    code: &'static str,
    until: Instant,
}

#[derive(Debug, Clone)]
struct Rustfs {
    media: Media,
    keys: Option<&'static [(&'static str, &'static str)]>,
    refusing: Option<Refusing>,
    revoked: Option<Instant>,
    unanswered: Option<&'static str>,
    limit: Option<Duration>,
    writes: Arc<Mutex<Vec<(String, String)>>>,
}

impl Rustfs {
    fn new(media: Media, keys: Option<&'static [(&'static str, &'static str)]>) -> Self { Self { media, keys, refusing: None, revoked: None, unanswered: None, limit: None, writes: Arc::default() } }

    fn server(&self) -> Server {
        let store = self.clone();
        let config = SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(http_client_fn(move |_, _| SharedHttpConnector::new(store.clone())))
            .region(Region::from_static("us-east-1"))
            .endpoint_url(STORE)
            .credentials_provider(SharedCredentialsProvider::new(KEY.credentials()))
            .timeout_config(self.limit.map_or_else(TimeoutConfig::disabled, |limit| TimeoutConfig::builder().operation_timeout(limit).build()))
            .build();
        Server::new(Engine::Rustfs, &config)
    }

    fn answer(&self, method: &str, path: &str, query: &str) -> (StatusCode, String) {
        let absent = || (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>".to_owned());
        let tags = |tags: &str| (StatusCode::OK, format!("<Tagging><TagSet>{tags}</TagSet></Tagging>"));
        match (method, path, self.media, self.keys) {
            ("GET", "/", ..) if self.revoked.is_some_and(|revoked| Instant::now() >= revoked) => (StatusCode::FORBIDDEN, "<Error><Code>InvalidAccessKeyId</Code></Error>".to_owned()),
            ("GET", "/media", ..) if self.unanswered.is_some_and(|setting| query.contains(setting)) => (StatusCode::INTERNAL_SERVER_ERROR, "<Error><Code>InternalError</Code></Error>".to_owned()),
            ("PUT", "/media", Media::Uncreatable, _) => (StatusCode::BAD_REQUEST, "<Error><Code>InvalidBucketName</Code></Error>".to_owned()),
            ("GET", "/", Media::Missing | Media::Uncreatable, _) => (StatusCode::OK, "<ListAllMyBucketsResult><Buckets></Buckets></ListAllMyBucketsResult>".to_owned()),
            ("GET", "/", ..) => (StatusCode::OK, format!("<ListAllMyBucketsResult><Buckets><Bucket><Name>{BUCKET}</Name></Bucket></Buckets></ListAllMyBucketsResult>")),
            ("GET", "/media", Media::Locked, _) if query.contains("tagging") => tags("<Tag><Key>object-lock-default-days</Key><Value>30</Value></Tag>"),
            ("GET", "/media", Media::Open | Media::LockedByObjectLock, _) if query.contains("tagging") => tags(""),
            ("GET", "/media", Media::LockedByObjectLock, _) if query.contains("object-lock") => {
                let rule = "<Rule><DefaultRetention><Mode>GOVERNANCE</Mode><Days>30</Days></DefaultRetention></Rule>";
                (StatusCode::OK, format!("<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled>{rule}</ObjectLockConfiguration>"))
            }
            ("GET", "/media", Media::Unread, _) if query.contains("tagging") => (StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code></Error>".to_owned()),
            ("GET", "/media", ..) if query.contains("list-type") => match self.refusing {
                Some(Refusing { code, until }) if Instant::now() < until => (StatusCode::FORBIDDEN, format!("<Error><Code>{code}</Code></Error>")),
                Some(_) | None => (StatusCode::OK, "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>".to_owned()),
            },
            ("GET", "/rustfs/admin/v3/user-info", _, Some(_)) => (StatusCode::OK, json!({ "policyName": USER }).to_string()),
            ("GET", "/rustfs/admin/v3/list-service-accounts", _, Some(keys)) => {
                let accounts = keys.iter().map(|(id, status)| json!({ "accessKey": id, "accountStatus": status })).collect::<Value>();
                (StatusCode::OK, json!({ "accounts": accounts }).to_string())
            }
            ("GET", ..) => absent(),
            _ => (StatusCode::OK, String::new()),
        }
    }

    fn written(&self) -> Vec<(String, String)> { self.writes.lock().clone() }
}

impl HttpConnector for Rustfs {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (path, query) = request.uri().split_once('?').unwrap_or((request.uri(), ""));
        let path = path.strip_prefix(STORE).unwrap_or(path);
        let path = path.strip_suffix('/').filter(|bucket| !bucket.is_empty()).unwrap_or(path);
        let (status, body) = self.answer(request.method(), path, query);
        if !matches!(request.method(), "GET" | "HEAD") {
            let sent = request.body().bytes().map_or_default(String::from_utf8_lossy).into_owned();
            self.writes.lock().push((format!("{} {}?{query}", request.method(), path.rsplit('/').next().unwrap_or(path)), sent));
        }
        HttpConnectorFuture::ready(Ok(HttpResponse::new(status.into(), SdkBody::from(body))))
    }
}

async fn plan<'request>(store: &Rustfs, management: Option<Management>, grant: Grant<'request>) -> Result<Plan<'request>, ProviderError> {
    let buckets = management.map(|management| (BUCKET, management)).into_iter().collect();
    store.server().plan(&Desired { buckets, users: [(USER, Some(grant))].into() }, ONE).await
}

async fn reconcile<'request>(store: &Rustfs, management: Option<Management>, grant: Grant<'request>) -> Result<Failures<'request>, ProviderError> {
    Ok(store.server().apply(plan(store, management, grant).await?, ONE).await)
}

fn allows(policy: &Value, action: &str, headers: &[(&str, &str)]) -> bool {
    let lists = |statement: &Value, field: &str, wanted: &str| statement.get(field).and_then(Value::as_array).is_some_and(|items| items.iter().any(|item| item == wanted));
    let sent = headers.iter().map(|(name, value)| (format!("s3:{}", name.to_ascii_lowercase()), json!(value))).collect::<Value>();
    let meets = |condition: &Value| *condition == json!({ "StringEquals": sent });
    let statements = policy.get("Statement").and_then(Value::as_array).into_iter().flatten();
    statements.into_iter().any(|statement| lists(statement, "Action", action) && lists(statement, "Resource", "arn:aws:s3:::media/*") && statement.get("Condition").is_none_or(meets))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RIGHTS]

#[rstest]
#[case::reader(Access::Read, Media::Open, [false; 5])]
#[case::writer(Access::Write, Media::Open, [true; 5])]
#[case::writer_of_a_bucket_somebody_locked_before(Access::Write, Media::Locked, [true, false, false, true, true])]
#[case::writer_beside_an_object_lock_that_lets_objects_be_hidden(Access::Write, Media::LockedByObjectLock, [true; 5])]
#[case::reader_of_a_locked_bucket(Access::Read, Media::Locked, [false; 5])]
#[case::writer_that_only_adds(Access::Append, Media::Open, [true, false, false, true, true])]
#[tokio::test]
async fn rights_follow_the_access_of_a_user_and_the_lock_of_its_bucket(#[case] access: Access<'static>, #[case] media: Media, #[case] rights: [bool; 5]) -> Result<(), Box<dyn core::error::Error>> {
    let store = Rustfs::new(media, None);
    let plan = plan(&store, None, Grant { bucket: BUCKET, access, key: KEY, .. }).await?;
    assert_eq!((plan.is_empty(), plan.locked().any(|name| name == BUCKET), store.written()), (false, media == Media::Locked, Vec::new()), "{plan:?}");
    let failures = store.server().apply(plan, ONE).await;
    assert_eq!(failures.into_errors().count(), 0, "failures of a grant the bucket allows");
    let (_, policy) = store.written().into_iter().find(|(request, _)| request.contains("add-canned-policy")).ok_or("the user gets no policy")?;
    let policy = parse::<Value>(policy.as_bytes())?;
    let allowed = [
        allows(&policy, "s3:PutObject", &[CREATE_ONLY]),
        allows(&policy, "s3:PutObject", &[]),
        allows(&policy, "s3:DeleteObject", &[]),
        allows(&policy, "s3:AbortMultipartUpload", &[]),
        allows(&policy, "s3:ListMultipartUploadParts", &[]),
    ];
    assert_eq!(allowed, rights, "new objects, writes without the condition, deletions, and the end and parts of an open upload with {policy}");
    assert!(allows(&policy, "s3:GetObject", &[]), "every user reads: {policy}");
    Ok(())
}

#[rstest]
#[case::user_of_a_missing_bucket(Media::Missing, None, Access::Write, Refusal::Absent)]
#[case::missing_bucket_to_adopt(Media::Missing, Some(Management::Adopt(BucketSpec::default())), Access::Write, Refusal::Absent)]
#[case::writer_beside_a_lock_nobody_could_read(Media::Unread, None, Access::Write, Refusal::State("its settings were not read, and a lock among them limits who may write"))]
#[tokio::test]
async fn a_grant_the_bucket_rules_out_writes_nothing(
    #[case] media: Media,
    #[case] management: Option<Management>,
    #[case] access: Access<'static>,
    #[case] want: Refusal,
) -> Result<(), ProviderError> {
    let store = Rustfs::new(media, None);
    let failures = reconcile(&store, management, Grant { bucket: BUCKET, access, key: KEY, .. }).await?;
    assert_eq!(failures.users.get(USER).and_then(ProviderError::refusal), Some(want), "{failures:?}");
    assert!(store.written().is_empty(), "requests of a refused grant: {:?}", store.written());
    Ok(())
}

#[tokio::test]
async fn a_bucket_nobody_could_create_gets_no_user() -> Result<(), ProviderError> {
    let store = Rustfs::new(Media::Uncreatable, None);
    let failures = reconcile(&store, Some(Management::Create(BucketSpec::default())), Grant { bucket: BUCKET, key: KEY, .. }).await?;
    assert_eq!(failures.buckets.get(BUCKET).map(|errors| errors.first().status()), Some(Some(StatusCode::BAD_REQUEST)), "{failures:?}");
    assert_eq!(failures.users.get(USER).and_then(ProviderError::refusal), Some(Refusal::Absent), "{failures:?}");
    assert_eq!(store.written().into_iter().map(|(request, _)| request).collect::<Vec<_>>(), ["PUT media?"], "nothing follows the bucket");
    Ok(())
}

// --- [BUCKETS_THAT_LEAVE]

#[rstest]
#[case::public_access("policy")]
#[case::expiry("lifecycle")]
#[case::origins("cors")]
#[tokio::test(start_paused = true)]
async fn a_bucket_is_given_up_once_all_it_loses_was_read(#[case] setting: &'static str) -> Result<(), ProviderError> {
    let store = Rustfs { unanswered: Some(setting), ..Rustfs::new(Media::Open, None) };
    let desired = Desired { buckets: [(BUCKET, Management::Relinquish)].into(), users: BTreeMap::new() };
    let failures = store.server().apply(store.server().plan(&desired, ONE).await?, ONE).await;
    let refusal = failures.buckets.get(BUCKET).and_then(|errors| errors.first().refusal());
    assert_eq!(refusal, Some(Refusal::State("a setting of the bucket was not read")), "{failures:?}");
    assert_eq!(store.written(), [], "changes beside an unread `{setting}`");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_bucket_whose_deletion_stops_halfway_is_closed_to_strangers() {
    let store = Rustfs { unanswered: Some("versions"), ..Rustfs::new(Media::Open, None) };
    let removed = store.server().remove(BUCKET, iter::empty()).await;
    assert_eq!(removed.as_ref().err().map(ProviderError::status), Some(Some(StatusCode::INTERNAL_SERVER_ERROR)), "{removed:?}");
    assert_eq!(store.written().into_iter().map(|(request, _)| request).collect::<Vec<_>>(), ["DELETE media?policy"], "{removed:?}");
}

// --- [KEYS]

#[rstest]
#[case::key_that_works(&[("current", "on")], None, &[])]
#[case::key_somebody_switched_off(&[("current", "off")], None, &["POST update-service-account?accessKey=current"])]
#[case::keys_nobody_states(&[("current", "on"), ("old", "on"), ("older", "off")], None, &["DELETE delete-service-accounts?accessKey=old", "DELETE delete-service-accounts?accessKey=older"])]
#[case::former_key_beside_the_new_one(&[("old", "on"), ("older", "on")], Some("old"), &["PUT add-service-accounts?", "DELETE delete-service-accounts?accessKey=older"])]
#[tokio::test]
async fn a_grant_keeps_its_own_keys_and_ends_all_others(
    #[case] keys: &'static [(&'static str, &'static str)],
    #[case] former: Option<&'static str>,
    #[case] want: &[&str],
) -> Result<(), ProviderError> {
    let store = Rustfs::new(Media::Open, Some(keys));
    let failures = reconcile(&store, None, Grant { bucket: BUCKET, key: KEY, former, .. }).await?;
    assert_eq!(failures.users.len(), 0, "{failures:?}");
    let written = store.written().into_iter().map(|(request, _)| request).filter(|request| request.contains("service-account")).collect::<Vec<_>>();
    assert_eq!(written, want, "in the order of the requests");
    Ok(())
}

#[rstest]
#[case::known_at_once("InvalidAccessKeyId", 0, None)]
#[case::remembered_as_unknown_for_a_minute("InvalidAccessKeyId", 60, None)]
#[case::never_known("InvalidAccessKeyId", 6000, Some(StatusCode::UNAUTHORIZED))]
#[case::known_with_another_secret("SignatureDoesNotMatch", 6000, Some(StatusCode::FORBIDDEN))]
#[tokio::test(start_paused = true)]
async fn a_new_key_is_waited_for_while_the_server_does_not_know_it(#[case] code: &'static str, #[case] refused: u64, #[case] want: Option<StatusCode>) {
    let started = Instant::now();
    let refusing = Some(Refusing { code, until: started + Duration::from_secs(refused) });
    let store = Rustfs { refusing, ..Rustfs::new(Media::Open, Some(&[("former", "on")])) };
    let rotated = store.server().rotate(USER, BUCKET, KEY, None).await;
    assert_eq!(rotated.as_ref().err().map(ProviderError::status), want.map(Some), "`{code}` for {refused} seconds: {rotated:?}");
    assert_eq!(started.elapsed() >= Duration::from_secs(1), code == "InvalidAccessKeyId" && refused > 0, "only an unknown key is worth a wait");
    let ended = store.written().iter().any(|(request, _)| request.contains("delete-service-accounts?accessKey=former"));
    assert_eq!(ended, want.is_none(), "the former key ends once the new one works");
}

#[tokio::test(start_paused = true)]
async fn a_call_ends_with_the_limit_of_its_caller_and_names_what_it_waited_for() {
    const LIMIT: Duration = Duration::from_secs(5);
    let (started, never) = (Instant::now(), Duration::from_hours(1));
    let refusing = Some(Refusing { code: "InvalidAccessKeyId", until: started + never });
    let store = Rustfs { refusing, revoked: Some(started + never), limit: Some(LIMIT), ..Rustfs::new(Media::Open, Some(&[])) };
    let rotated = store.server().rotate(USER, BUCKET, KEY, None).await;
    assert_eq!((rotated.err().and_then(|error| error.status()), started.elapsed().as_secs()), (Some(StatusCode::UNAUTHORIZED), LIMIT.as_secs()), "a key the server never knows");
    let revoked = store.server().revoke(USER, KEY).await;
    let accepted = Some(Refusal::State("the server still accepts its former access key"));
    assert_eq!((revoked.err().and_then(|error| error.refusal()), started.elapsed().as_secs()), (accepted, 2 * LIMIT.as_secs()), "a key the server never refuses");
}

#[rstest]
#[case::refused_at_once(0, None)]
#[case::accepted_for_another_half_minute(30, None)]
#[case::never_refused(6000, Some(Refusal::State("the server still accepts its former access key")))]
#[tokio::test(start_paused = true)]
async fn a_revoked_user_is_gone_once_the_server_refuses_its_key(
    #[case] accepted: u64,
    #[case] want: Option<Refusal>,
    #[values(None, Some(CURRENT))] keys: Option<&'static [(&'static str, &'static str)]>,
) {
    let started = Instant::now();
    let store = Rustfs { revoked: Some(started + Duration::from_secs(accepted)), ..Rustfs::new(Media::Open, keys) };
    let revoked = store.server().revoke(USER, KEY).await;
    assert_eq!((revoked.is_err(), revoked.as_ref().err().and_then(ProviderError::refusal)), (want.is_some(), want), "after {accepted} seconds: {revoked:?}");
    assert!(want.is_some() || started.elapsed() >= Duration::from_secs(accepted), "it returned while the server still took the key");
    assert_eq!(store.written().iter().any(|(request, _)| request.contains("remove-user")), keys.is_some(), "a user that is gone already needs no request");
}
