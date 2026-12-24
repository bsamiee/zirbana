use core::assert_matches;
use core::error::Error;
use core::mem::DropGuard;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextMut;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{BehaviorVersion, ConfigBag, Credentials, Intercept, Region, RuntimeComponents, SharedCredentialsProvider};
use aws_sdk_s3::error::{BoxError, ProvideErrorMetadata};
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::ObjectLockRetentionMode::{Compliance, Governance};
use aws_sdk_s3::types::{
    BucketLifecycleConfiguration, DefaultRetention, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetention,
    ObjectLockRetentionMode, ObjectLockRule, Tag, Tagging, TransitionDefaultMinimumObjectSize,
};
use aws_types::SdkConfig;
use aws_types::sdk_config::TimeSource;
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use tiny_http::{Method, Response};
use url::form_urlencoded;
use zirbana_object_storage::buckets::ObjectLock;
use zirbana_object_storage::buckets::access::PolicyChange;
use zirbana_object_storage::buckets::lifecycle::RuleChange;
use zirbana_object_storage::seaweedfs::{BucketConfiguration, BucketSpec, Identity, RuleNames, Server, Tenant, TenantChange, TenantOutcome};
use zirbana_object_storage::{AccessKey, StorageError};

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "portfolio-files";
const CURRENT: &str = "AKIACURRENTEXAMPLE1";
const OLD: &str = "AKIAOLDESTEXAMPLE2";
const INACTIVE: &str = "AKIARETIREDKEY0003";
const RULES: RuleNames<'static> = RuleNames { public_statement: "PlatformPublicRead", expiration_rule: "platform-expire" };

const CLOCK: Duration = Duration::from_hours(500_000);
const DAY: f64 = 86_400.0;
const KEY: &str = "ledger";
const UPLOAD: (&str, &str) = ("quarterly", "5ba90955e311777b");
const TAG: (&str, &str) = ("owner", "finance");

const DAYS_SINCE_WRITTEN: [(&str, f64); 6] = [("v5", 0.5), ("v4", 3.25), ("v3", 12.75), ("v2", 20.25), ("v1", 30.0), ("null", 52.0)];

const HELD_BEFORE: [(&str, ObjectLockRetentionMode, f64); 3] = [("v5", Compliance, 189.0), ("v4", Governance, 39.0), ("v3", Compliance, 2.0)];

const SIXTY_DAYS: [(&str, ObjectLockRetentionMode, f64); 6] =
    [("v5", Compliance, 189.0), ("v4", Governance, 56.75), ("v3", Compliance, 47.25), ("v2", Governance, 39.75), ("v1", Governance, 30.0), ("null", Governance, 8.0)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct FixedClock;

impl TimeSource for FixedClock {
    fn now(&self) -> SystemTime { SystemTime::UNIX_EPOCH + CLOCK }
}

#[derive(Debug)]
struct CloseConnection;

impl Intercept for CloseConnection {
    fn name(&self) -> &'static str { "CloseConnection" }

    fn modify_before_transmit(&self, context: &mut BeforeTransmitInterceptorContextMut<'_>, _: &RuntimeComponents, _: &mut ConfigBag) -> Result<(), BoxError> {
        context.request_mut().headers_mut().insert("connection", "close");
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Interruption {
    PageDenied,
    HoldDenied,
    Disconnected,
}

#[derive(Debug, Default)]
struct Contents {
    documents: BTreeMap<String, String>,
    holds_written: Vec<String>,
    upload_open: bool,
    interruption: Option<Interruption>,
}

struct Peer {
    contents: Arc<Mutex<Contents>>,
    owner: aws_sdk_s3::Client,
    server: Server,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn access_policy(bucket: &str, lock: bool) -> Value {
    let actions = if lock {
        vec!["s3:GetObject", "s3:PutObject", "s3:ListBucket"]
    } else {
        vec!["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"]
    };
    json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Effect": "Allow",
            "Action": actions,
            "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")]
        }]
    })
}

fn keys<const N: usize>(entries: [(&str, StatusType); N], policy: Option<Value>) -> Identity { Identity { keys: entries.map(|(key, status)| (key.to_owned(), status)).into(), policy } }

fn governance(days: u32) -> ObjectLock { ObjectLock { enabled: true, mode: Some("GOVERNANCE".to_owned()), days: Some(days), years: None } }

fn key_status(key: &str, status: StatusType) -> TenantChange { TenantChange::UpdateAccessKey { user: BUCKET.to_owned(), key: key.to_owned(), status } }

fn refusal(code: &str) -> String { format!("<Error><Code>{code}</Code></Error>") }

const fn thirty_days(mode: ObjectLockRetentionMode) -> [(&'static str, ObjectLockRetentionMode, f64); 4] {
    [("v5", Compliance, 189.0), ("v4", Governance, 39.0), ("v3", Compliance, 17.25), ("v2", mode, 9.75)]
}

fn day(offset: f64) -> DateTime { DateTime::from_secs_f64(offset.mul_add(DAY, CLOCK.as_secs_f64())) }

fn version_page(key: Option<&str>, version: Option<&str>) -> String {
    let (first, last) = DAYS_SINCE_WRITTEN.split_at(3);
    let versions = |page: &[(&str, f64)]| {
        page.iter().format_with("", |(id, age), write| write(&format_args!("<Version><Key>{KEY}</Key><VersionId>{id}</VersionId><LastModified>{}</LastModified></Version>", day(-age)))).to_string()
    };
    let (entries, next) = match (key, version) {
        (None, None) => (versions(first), Some("v3")),
        (Some(KEY), Some("v3")) => (format!("<DeleteMarker><Key>{KEY}</Key><VersionId>removed</VersionId></DeleteMarker>"), Some("removed")),
        (Some(KEY), Some("removed")) => (versions(last), None),
        _ => (String::new(), None),
    };
    let cursor = next.map_or_default(|id| format!("<NextKeyMarker>{KEY}</NextKeyMarker><NextVersionIdMarker>{id}</NextVersionIdMarker><IsTruncated>true</IsTruncated>"));
    format!("<ListVersionsResult>{cursor}{entries}</ListVersionsResult>")
}

impl Contents {
    fn answer(&mut self, method: &Method, url: &str, body: String) -> Option<(u16, String)> {
        const ABSENT: [(&str, &str); 5] = [
            ("lifecycle", "NoSuchLifecycleConfiguration"),
            ("object-lock", "ObjectLockConfigurationNotFoundError"),
            ("policy", "NoSuchBucketPolicy"),
            ("retention", "ObjectLockConfigurationNotFoundError"),
            ("tagging", "NoSuchTagSet"),
        ];
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let query = form_urlencoded::parse(query.as_bytes()).collect::<BTreeMap<_, _>>();
        let value = |name: &str| query.get(name).map(Cow::as_ref);
        let key = path.strip_prefix('/').and_then(|path| path.split_once('/')).and_then(|(bucket, key)| (bucket == BUCKET).then_some(key));
        let version = value("versionId").filter(|id| DAYS_SINCE_WRITTEN.iter().any(|(known, _)| known == id));
        let document = ABSENT.iter().find(|(name, _)| query.contains_key(*name)).filter(|(name, _)| match key {
            Some("") => *name != "retention",
            Some(KEY) => *name == "retention" && version.is_some(),
            _ => false,
        });
        let interruption = self.interruption.filter(|interruption| match interruption {
            Interruption::PageDenied => value("version-id-marker") == Some("v3"),
            Interruption::HoldDenied | Interruption::Disconnected => method == &Method::Put && version == Some("v2"),
        });
        let answer = match (method, key) {
            _ if matches!(interruption, Some(Interruption::PageDenied | Interruption::HoldDenied)) => (403, refusal("AccessDenied")),
            (Method::Post, None) => (404, format!("<ErrorResponse>{}</ErrorResponse>", refusal("NoSuchEntity"))),
            (Method::Head, Some("")) => (200, String::new()),
            (Method::Get, Some("")) if query.contains_key("versions") => (200, version_page(value("key-marker"), value("version-id-marker"))),
            (Method::Get, Some("")) if query.contains_key("uploads") => {
                let open = self.upload_open.then(|| format!("<Upload><Key>{}</Key><UploadId>{}</UploadId></Upload>", UPLOAD.0, UPLOAD.1));
                (200, format!("<ListMultipartUploadsResult>{}</ListMultipartUploadsResult>", open.unwrap_or_default()))
            }
            (Method::Get, _) if let Some((_, absent)) = document => self.documents.get(url).map_or_else(|| (404, refusal(absent)), |stored| (200, stored.clone())),
            (Method::Put, _) if document.is_some() => {
                self.holds_written.extend(version.map(str::to_owned));
                self.documents.insert(url.to_owned(), body);
                (200, String::new())
            }
            (Method::Delete, Some(key)) if value("uploadId").map(|id| (key, id)) == Some(UPLOAD) => {
                self.upload_open = false;
                (204, String::new())
            }
            _ => (501, refusal("NotImplemented")),
        };
        (interruption != Some(Interruption::Disconnected)).then_some(answer)
    }
}

impl Peer {
    async fn run(operation: impl AsyncFnOnce(&Self) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        let listener = Arc::new(tiny_http::Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?);
        let contents = Arc::<Mutex<Contents>>::default();
        let (requests, state) = (Arc::clone(&listener), Arc::clone(&contents));
        let responses = tokio::task::spawn_blocking(move || {
            requests.incoming_requests().try_for_each(|mut request| {
                let body = io::read_to_string(request.as_reader())?;
                let answer = state.lock().unwrap_or_else(PoisonError::into_inner).answer(request.method(), request.url(), body);
                match answer {
                    Some((status, text)) => request.respond(Response::from_string(text).with_status_code(status)),
                    None => {
                        drop(request.into_writer());
                        Ok(())
                    }
                }
            })
        });
        let listening = DropGuard::new(listener, |listener| listener.unblock());
        let shared = SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(aws_smithy_http_client::Builder::new().pool_max_idle_per_host(0).build_http())
            .region(Region::new("us-east-1"))
            .endpoint_url(format!("http://{}", listening.server_addr()))
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new("administration-id", "admin-fixture", None, None, "loopback")))
            .retry_config(RetryConfig::disabled())
            .time_source(FixedClock)
            .build();
        let owner = aws_sdk_s3::Client::from_conf(aws_sdk_s3::config::Builder::from(&shared).force_path_style(true).interceptor(CloseConnection).build());
        let server = Server::new(owner.clone(), aws_sdk_iam::Client::new(&shared));
        let peer = Self { contents, owner, server };
        peer.seed().await?;
        let result = operation(&peer).await;
        drop(listening);
        responses.await??;
        result
    }

    async fn seed(&self) -> Result<(), Box<dyn Error>> {
        let lock = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).build();
        self.owner.put_object_lock_configuration().bucket(BUCKET).object_lock_configuration(lock).send().await?;
        let tags = Tagging::builder().tag_set(Tag::builder().key(TAG.0).value(TAG.1).build()?).build()?;
        self.owner.put_bucket_tagging().bucket(BUCKET).tagging(tags).send().await?;
        for (id, mode, until) in HELD_BEFORE {
            let hold = ObjectLockRetention::builder().mode(mode).retain_until_date(day(until)).build();
            self.owner.put_object_retention().bucket(BUCKET).key(KEY).version_id(id).retention(hold).send().await?;
        }
        Ok(())
    }

    fn contents(&self) -> MutexGuard<'_, Contents> { self.contents.lock().unwrap_or_else(PoisonError::into_inner) }

    async fn plan(&self, days: u32) -> Result<Vec<TenantChange>, Box<dyn Error>> {
        let spec = BucketSpec { append_only: true, expiration_days: NonZero::new(days), ..BucketSpec::default() };
        let user = Some(keys([(CURRENT, StatusType::Active)], Some(access_policy(BUCKET, true))));
        let observed = self.server.observe([BUCKET], NonZero::<usize>::MIN).await.remove(BUCKET).ok_or("the bucket was not observed")?;
        observed.and_then(|tenant| Tenant { user, ..tenant }.plan(BUCKET, Some((CURRENT, spec)), RULES)).map_err(|errors| format!("{errors:?}").into())
    }

    async fn apply<'change>(&self, changes: &'change [TenantChange]) -> Result<TenantOutcome<'change>, Box<dyn Error>> {
        self.server.apply(changes, |_| None, NonZero::<usize>::MIN).await.remove(BUCKET).ok_or_else(|| "no change was planned".into())
    }

    async fn tags(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        Ok(self.owner.get_bucket_tagging().bucket(BUCKET).send().await?.tag_set.into_iter().map(|tag| (tag.key, tag.value)).collect())
    }

    async fn hold(&self, id: &'static str) -> Result<Option<(&'static str, ObjectLockRetentionMode, f64)>, Box<dyn Error>> {
        match self.owner.get_object_retention().bucket(BUCKET).key(KEY).version_id(id).send().await {
            Ok(answer) => {
                let (mode, until) = answer.retention.and_then(|hold| hold.mode.zip(hold.retain_until_date)).ok_or("a hold without a mode or date")?;
                Ok(Some((id, mode, (until.as_secs_f64() - CLOCK.as_secs_f64()) / DAY)))
            }
            Err(error) if error.code() == Some("ObjectLockConfigurationNotFoundError") => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn interrupted(&self, changes: &[TenantChange], days: u32) -> Result<StorageError, Box<dyn Error>> {
        let default = TenantChange::PutObjectLockConfiguration { bucket: BUCKET.to_owned(), retention_days: Some(days) };
        let sweep = TenantChange::RetainVersions { bucket: BUCKET.to_owned(), days };
        let outcome = self.apply(changes).await?;
        let (step, error) = outcome.failed.ok_or("the interrupted rule was reported complete")?;
        assert_eq!((outcome.completed, step), (vec![&default], &sweep), "{error:?}");
        assert_eq!(self.tags().await?, BTreeMap::from([(TAG.0.to_owned(), TAG.1.to_owned())]), "no completion is recorded after {error:?}");
        assert_eq!(Some(self.plan(days).await?.as_slice()), changes.get(1..), "remaining work after {error}");
        Ok(error)
    }

    async fn retain(&self, days: u32, expected: &[(&str, ObjectLockRetentionMode, f64)]) -> Result<(), Box<dyn Error>> {
        let changes = self.plan(days).await?;
        assert_matches!(self.apply(&changes).await?, TenantOutcome { failed: None, .. }, "{days} days");
        let mut holds = Vec::new();
        for (id, _) in DAYS_SINCE_WRITTEN {
            holds.extend(self.hold(id).await?);
        }
        assert_eq!(holds, expected, "days until each hold ends under a rule of {days} days");
        assert_eq!(self.tags().await?.get(TAG.0).map(String::as_str), Some(TAG.1), "the owner's tag after {days} days");
        assert_eq!(self.plan(days).await?, [], "a fresh observation after {days} days");
        Ok(())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::fresh(None, false, false, vec![
    TenantChange::CreateBucket { bucket: BUCKET.to_owned() },
    TenantChange::CreateUser { user: BUCKET.to_owned() },
    TenantChange::CreateAccessKey { user: BUCKET.to_owned() },
    TenantChange::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }
])]
#[case::bucket_alone(None, true, false, vec![
    TenantChange::CreateUser { user: BUCKET.to_owned() },
    TenantChange::CreateAccessKey { user: BUCKET.to_owned() },
    TenantChange::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }
])]
#[case::identity_alone(
    Some(keys([(CURRENT, StatusType::Active)], Some(access_policy(BUCKET, false)))),
    false, false,
    vec![TenantChange::CreateBucket { bucket: BUCKET.to_owned() }]
)]
#[case::current(
    Some(keys([(CURRENT, StatusType::Active), (INACTIVE, StatusType::Inactive)], Some(access_policy(BUCKET, false)))),
    true, false, vec![]
)]
#[case::missing_key(
    Some(keys([], Some(access_policy(BUCKET, false)))),
    true, false, vec![TenantChange::CreateAccessKey { user: BUCKET.to_owned() }]
)]
#[case::inactive_key(
    Some(keys([(CURRENT, StatusType::Inactive)], Some(access_policy(BUCKET, false)))),
    true, false, vec![key_status(CURRENT, StatusType::Active)]
)]
#[case::missing_policy(
    Some(keys([(CURRENT, StatusType::Active)], None)),
    true, false, vec![TenantChange::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }]
)]
#[case::wrong_policy_bucket(
    Some(keys([(CURRENT, StatusType::Active)], Some(access_policy("other-files", false)))),
    true, false, vec![TenantChange::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }]
)]
#[case::rotation_and_lock(
    Some(keys([(CURRENT, StatusType::Inactive), (OLD, StatusType::Active), (INACTIVE, StatusType::Inactive)], Some(access_policy(BUCKET, false)))),
    true, true, vec![
        TenantChange::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, true) },
        TenantChange::PutBucketVersioning { bucket: BUCKET.to_owned() },
        TenantChange::PutObjectLockConfiguration { bucket: BUCKET.to_owned(), retention_days: Some(36_500) },
        TenantChange::RetainVersions { bucket: BUCKET.to_owned(), days: 36_500 },
        key_status(CURRENT, StatusType::Active),
        TenantChange::ConfirmAccess { user: BUCKET.to_owned() },
        key_status(OLD, StatusType::Inactive)
    ]
)]
#[case::already_active_replacement(
    Some(keys([(CURRENT, StatusType::Active), (OLD, StatusType::Active)], Some(access_policy(BUCKET, false)))),
    true, false, vec![TenantChange::ConfirmAccess { user: BUCKET.to_owned() }, key_status(OLD, StatusType::Inactive)]
)]
fn replacement_access_is_established_before_old_keys_are_retired(
    #[case] user: Option<Identity>,
    #[case] bucket: bool,
    #[case] lock: bool,
    #[case] expected: Vec<TenantChange>,
) -> Result<(), NEVec<StorageError>> {
    let observed = Tenant { bucket: bucket.then(BucketConfiguration::default), user };
    assert_eq!(observed.plan(BUCKET, Some((CURRENT, BucketSpec { append_only: lock, ..BucketSpec::default() })), RULES)?, expected, "{observed:?}");
    Ok(())
}

#[rstest]
#[case::kept_until_the_objects_expire(ObjectLock::default(), true, Some(30), true, true, Some(30))]
#[case::already_locked(governance(30), true, Some(30), false, false, Some(30))]
#[case::one_compliance_year_can_end_after_365_days(
    ObjectLock { enabled: true, mode: Some("COMPLIANCE".to_owned()), days: None, years: Some(1) },
    true, Some(366), false, true, Some(366)
)]
#[case::expiry_past_the_longest_retention(governance(30), true, Some(40_000), false, true, Some(36_500))]
#[case::unlocked_buckets_stop_keeping_replaced_versions(governance(30), false, None, false, true, None)]
fn locked_buckets_keep_every_version_while_their_objects_live(
    #[case] object_lock: ObjectLock,
    #[case] locked: bool,
    #[case] days: Option<u32>,
    #[case] versioned: bool,
    #[case] retained: bool,
    #[case] retention_days: Option<u32>,
) -> Result<(), NEVec<StorageError>> {
    let user = keys([(CURRENT, StatusType::Active)], Some(access_policy(BUCKET, locked)));
    let observed = Tenant { bucket: Some(BucketConfiguration { object_lock, ..BucketConfiguration::default() }), user: Some(user) };
    let spec = BucketSpec { append_only: locked, expiration_days: days.and_then(NonZero::new), ..BucketSpec::default() };
    let changes = observed.plan(BUCKET, Some((CURRENT, spec)), RULES)?;
    let [bucket, other] = [BUCKET; 2].map(str::to_owned);
    let expected = versioned
        .then_some(TenantChange::PutBucketVersioning { bucket })
        .into_iter()
        .chain(retained.then_some(TenantChange::PutObjectLockConfiguration { bucket: other, retention_days }))
        .chain(retention_days.map(|duration| TenantChange::RetainVersions { bucket: BUCKET.to_owned(), days: duration }))
        .collect::<Vec<_>>();
    let (lifecycle, lock): (Vec<_>, Vec<_>) = changes.into_iter().partition(|change| matches!(change, TenantChange::ChangeBucketLifecycle { .. }));
    assert_eq!(lock, expected);
    assert_matches!(&*lifecycle, [TenantChange::ChangeBucketLifecycle { change: RuleChange::Put { rules, .. }, .. }] if rules.rules().iter().all(|rule| {
        rule.noncurrent_version_expiration().is_some() && rule.expiration().and_then(LifecycleExpiration::days) == days.map(u32::cast_signed)
    }));
    Ok(())
}

#[tokio::test]
async fn failed_access_confirmation_keeps_the_old_key_and_the_siblings_receipt() -> Result<(), Box<dyn Error>> {
    let peer = tiny_http::Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let deadline = Duration::from_secs(8);
    let server = Server::connect(&format!("http://{}", peer.server_addr()), "us-east-1", AccessKey { id: "administration-id", secret: "admin-fixture", session_token: None }, deadline);
    let responses = tokio::task::spawn_blocking(move || {
        let receive = |operation| peer.recv_timeout(deadline)?.ok_or_else(|| io::Error::other(operation));
        let signed_by = |request: &tiny_http::Request, id: &str| {
            let auth = format!("AWS4-HMAC-SHA256 Credential={id}/");
            assert!(request.headers().iter().any(|field| field.field.equiv("Authorization") && field.value.as_str().starts_with(&auth)));
        };
        let mut issue = receive("IAM key creation never reached the peer")?;
        signed_by(&issue, "administration-id");
        assert_eq!((issue.method(), issue.url()), (&Method::Post, "/"));
        let mut form = String::new();
        issue.as_reader().read_to_string(&mut form)?;
        let fields = form.split('&').collect::<BTreeSet<_>>();
        assert_eq!(fields, ["Action=CreateAccessKey", "Version=2010-05-08", "UserName=portfolio-files", "AccessKeyId=AKIACURRENTEXAMPLE1", "SecretAccessKey=sample%2B%2F%3D%26"].into());
        issue.respond(Response::from_string(concat!(
            "<CreateAccessKeyResponse><CreateAccessKeyResult><AccessKey><UserName>portfolio-files</UserName>",
            "<AccessKeyId>AKIACURRENTEXAMPLE1</AccessKeyId><Status>Active</Status><SecretAccessKey>sample+/=&amp;</SecretAccessKey>",
            "<CreateDate>2026-12-19T22:45:00Z</CreateDate></AccessKey></CreateAccessKeyResult>",
            "<ResponseMetadata><RequestId>created-key</RequestId></ResponseMetadata></CreateAccessKeyResponse>"
        )))?;

        let confirm = receive("the SDK never attempted to use the replacement key")?;
        signed_by(&confirm, CURRENT);
        let (path, query) = confirm.url().split_once('?').ok_or_else(|| io::Error::other("missing ListObjectsV2 query"))?;
        assert_eq!((confirm.method(), path), (&Method::Get, "/portfolio-files/"));
        assert_eq!(query.split('&').collect::<BTreeSet<_>>(), ["list-type=2", "max-keys=1"].into());
        confirm.respond(Response::from_string("<Error><Code>AccessDenied</Code><Message>replacement ACL has not loaded</Message></Error>").with_status_code(403))?;

        let sibling = receive("the independent bucket creation never reached the peer")?;
        signed_by(&sibling, "administration-id");
        assert_eq!((sibling.method(), sibling.url()), (&Method::Put, "/shop-files/"));
        sibling.respond(Response::empty(200))
    });
    let id = SecretString::from(CURRENT);
    let secret = SecretString::from("sample+/=&");
    let steps = [
        TenantChange::CreateAccessKey { user: BUCKET.to_owned() },
        TenantChange::ConfirmAccess { user: BUCKET.to_owned() },
        key_status(OLD, StatusType::Inactive),
        TenantChange::CreateBucket { bucket: "shop-files".to_owned() },
    ];
    let outcome = server.apply(&steps, |_| Some((&id, &secret)), NonZero::<usize>::MIN);
    let (outcome, responses) = tokio::join!(outcome, responses);
    responses??;
    let portfolio = outcome.get(BUCKET).ok_or("portfolio outcome missing")?;
    let shop = outcome.get("shop-files").ok_or("shop outcome missing")?;
    assert_eq!(portfolio.completed, [&steps[0]]);
    assert_matches!(
        &portfolio.failed,
        Some((step, StorageError::Rejected { request, code: Some(code), source, .. }))
            if *step == &steps[1] && (request.subject.as_str(), code.as_str()) == (BUCKET, "AccessDenied") && format!("{source:?}").contains("replacement ACL has not loaded")
    );
    assert_eq!(shop.completed, [&steps[3]]);
    assert!(shop.failed.is_none());
    Ok(())
}

#[test]
fn retiring_a_share_retracts_its_access_and_keeps_independent_bucket_configuration() -> Result<(), Box<dyn Error>> {
    let native_rule = LifecycleRule::builder()
        .id("archive-uploads")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(90).build())
        .build()?;
    let managed_rule = LifecycleRule::builder()
        .id("platform-expire")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("").build())
        .expiration(LifecycleExpiration::builder().days(14).build())
        .build()?;
    let private = json!({
        "Sid": "Analytics", "Effect": "Allow", "Principal": { "AWS": "arn:aws:iam::111122223333:role/analytics" },
        "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{BUCKET}/archive/*")
    });
    let public = json!({
        "Sid": "PlatformPublicRead", "Effect": "Allow", "Principal": "*",
        "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{BUCKET}/*")
    });
    let minimum = TransitionDefaultMinimumObjectSize::VariesByStorageClass;
    let bucket = BucketConfiguration {
        policy: Some(json!({ "Version": "2012-10-17", "Statement": [private, public] })),
        lifecycle: Some(GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(vec![managed_rule, native_rule.clone()])).transition_default_minimum_object_size(minimum.clone()).build()),
        ..BucketConfiguration::default()
    };
    let user = keys([(CURRENT, StatusType::Active), (OLD, StatusType::Active), (INACTIVE, StatusType::Inactive)], None);
    let expected = [
        key_status(CURRENT, StatusType::Inactive),
        key_status(OLD, StatusType::Inactive),
        TenantChange::ChangeBucketPolicy { bucket: BUCKET.to_owned(), change: PolicyChange::Put(json!({ "Version": "2012-10-17", "Statement": [private] })) },
        TenantChange::ChangeBucketLifecycle {
            bucket: BUCKET.to_owned(),
            change: RuleChange::Put { rules: BucketLifecycleConfiguration::builder().rules(native_rule.clone()).build()?, minimum: Some(minimum.clone()) },
        },
    ];
    let observed = Tenant { bucket: Some(bucket), user: Some(user) };
    assert_matches!(observed.plan(BUCKET, None, RULES), Ok(got) if got == expected, "{expected:?}");
    let retired = Tenant {
        user: Some(keys([(CURRENT, StatusType::Inactive), (OLD, StatusType::Inactive), (INACTIVE, StatusType::Inactive)], None)),
        bucket: Some(BucketConfiguration {
            policy: Some(json!({ "Version": "2012-10-17", "Statement": [private] })),
            lifecycle: Some(GetBucketLifecycleConfigurationOutput::builder().rules(native_rule).transition_default_minimum_object_size(minimum).build()),
            ..BucketConfiguration::default()
        }),
    };
    assert_matches!(retired.plan(BUCKET, None, RULES), Ok(steps) if steps.is_empty());
    Ok(())
}

#[test]
fn unowned_anonymous_access_and_unrepresentable_expiry_are_reported_together() {
    let days = NonZero::<u32>::MIN.saturating_add(i32::MAX.cast_unsigned());
    let policy = json!({
        "Version": "2012-10-17",
        "Statement": {
            "Sid": "ForeignRead", "Effect": "Allow", "Principal": { "AWS": ["*"] },
            "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{BUCKET}/*")
        }
    });
    let observed = Tenant { bucket: Some(BucketConfiguration { policy: Some(policy), lifecycle: None, ..BucketConfiguration::default() }), user: None };
    let request = BucketSpec { expiration_days: Some(days), ..BucketSpec::default() };
    assert_matches!(
        observed.plan(BUCKET, Some((CURRENT, request)), RULES),
        Err(errors) if matches!(
            errors.split_first(),
            (StorageError::Refused { subject, .. }, [StorageError::Input { request: expiry, .. }])
                if subject == BUCKET && expiry.subject == BUCKET
        )
    );
    let malformed = Tenant { bucket: Some(BucketConfiguration { policy: Some(json!({ "Version": "2012-10-17" })), lifecycle: None, ..BucketConfiguration::default() }), user: None };
    assert_matches!(
        malformed.plan(BUCKET, Some((CURRENT, BucketSpec::default())), RULES),
        Err(errors) if matches!(errors.split_first(), (StorageError::Unreadable { request: read, .. }, []) if (read.operation, read.subject.as_str()) == ("GetBucketPolicy", BUCKET))
    );
}

#[tokio::test]
async fn a_shorter_default_keeps_the_deadlines_of_versions_held_across_pages() -> Result<(), Box<dyn Error>> {
    Peer::run(async |peer| {
        peer.retain(30, &thirty_days(Governance)).await?;
        peer.retain(60, &SIXTY_DAYS).await?;
        peer.retain(30, &SIXTY_DAYS).await
    })
    .await
}

#[tokio::test]
async fn an_open_upload_and_a_longer_compliance_default_survive_a_stale_plan() -> Result<(), Box<dyn Error>> {
    Peer::run(async |peer| {
        peer.contents().upload_open = true;
        let changes = peer.plan(30).await?;
        let rule = ObjectLockRule::builder().default_retention(DefaultRetention::builder().mode(Compliance).days(90).build()).build();
        let lock = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).rule(rule).build();
        peer.owner.put_object_lock_configuration().bucket(BUCKET).object_lock_configuration(lock.clone()).send().await?;

        assert_matches!(peer.interrupted(&changes, 30).await?, StorageError::Refused { subject, .. } if subject == BUCKET, "open multipart upload {UPLOAD:?}");
        assert_eq!(peer.owner.get_object_lock_configuration().bucket(BUCKET).send().await?.object_lock_configuration, Some(lock), "an owner extended the default after planning");
        let pending = peer.owner.list_multipart_uploads().bucket(BUCKET).send().await?;
        assert_matches!(pending.uploads(), [upload] if upload.key().zip(upload.upload_id()) == Some(UPLOAD), "the pending upload belongs to the owner");
        peer.owner.abort_multipart_upload().bucket(BUCKET).key(UPLOAD.0).upload_id(UPLOAD.1).send().await?;
        peer.retain(30, &thirty_days(Compliance)).await
    })
    .await
}

#[rstest]
#[case::second_page_denied(Interruption::PageDenied, 9.75, |error: &StorageError| matches!(
    error, StorageError::Rejected { request, status: Some(StatusCode::FORBIDDEN), code: Some(code), .. }
        if (request.operation, request.subject.as_str(), code.as_str()) == ("ListObjectVersions", BUCKET, "AccessDenied")
))]
#[case::hold_denied(Interruption::HoldDenied, 9.75, |error: &StorageError| matches!(
    error, StorageError::Rejected { request, status: Some(StatusCode::FORBIDDEN), code: Some(code), .. }
        if (request.operation, request.subject.as_str(), code.as_str()) == ("PutObjectRetention", "portfolio-files/ledger@v2", "AccessDenied")
))]
#[case::hold_reply_lost(Interruption::Disconnected, 39.75, |error: &StorageError| matches!(
    error, StorageError::Unconfirmed { request, status: None, code: None, .. }
        if (request.operation, request.subject.as_str()) == ("PutObjectRetention", "portfolio-files/ledger@v2")
))]
#[tokio::test]
async fn an_interrupted_extension_resumes_without_rewriting_accepted_holds(
    #[case] interruption: Interruption,
    #[case] held: f64,
    #[case] expected: fn(&StorageError) -> bool,
) -> Result<(), Box<dyn Error>> {
    Peer::run(async |peer| {
        peer.retain(30, &thirty_days(Governance)).await?;
        let changes = peer.plan(60).await?;
        peer.contents().holds_written.clear();
        peer.contents().interruption = Some(interruption);
        let error = peer.interrupted(&changes, 60).await?;
        assert!(expected(&error), "{interruption:?} returned {error:?}");
        assert_eq!(peer.hold("v2").await?, Some(("v2", Governance, held)), "{interruption:?}");

        peer.contents().interruption = None;
        peer.retain(60, &SIXTY_DAYS).await?;
        assert_eq!(peer.contents().holds_written.iter().sorted_unstable().collect::<Vec<_>>(), ["null", "v1", "v2", "v3", "v4"], "holds accepted before and after {interruption:?}");
        Ok(())
    })
    .await
}
