use core::assert_matches;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, TransitionDefaultMinimumObjectSize};
use nonempty_collections::NEVec;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use tiny_http::{Method, Response};
use zirbana_object_storage::buckets::ObjectLock;
use zirbana_object_storage::buckets::access::PolicyChange;
use zirbana_object_storage::buckets::lifecycle::RuleChange;
use zirbana_object_storage::seaweedfs::{BucketConfiguration, BucketSpec, Identity, RuleNames, Server, Tenant, TenantChange};
use zirbana_object_storage::{AccessKey, StorageError};

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "portfolio-files";
const CURRENT: &str = "AKIACURRENTEXAMPLE1";
const OLD: &str = "AKIAOLDESTEXAMPLE2";
const INACTIVE: &str = "AKIARETIREDKEY0003";
const RULES: RuleNames<'static> = RuleNames { public_statement: "PlatformPublicRead", expiration_rule: "platform-expire" };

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
async fn failed_access_confirmation_keeps_the_old_key_and_the_siblings_receipt() -> Result<(), Box<dyn core::error::Error>> {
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
fn retiring_a_share_retracts_its_access_and_keeps_independent_bucket_configuration() -> Result<(), Box<dyn core::error::Error>> {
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
