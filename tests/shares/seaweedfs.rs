use core::assert_matches;
use core::num::NonZero;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, TransitionDefaultMinimumObjectSize};
use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_document::measure::Days;
use zirbana_shares::error::{Call, SharesError};
use zirbana_shares::seaweedfs::buckets::Configuration;
use zirbana_shares::seaweedfs::{Action, BucketPolicy, Identity, Objects, plan, policy};

const BUCKET: &str = "portfolio-files";
const CURRENT: &str = "AKIACURRENTEXAMPLE1";
const OLD: &str = "AKIAOLDESTEXAMPLE2";
const INACTIVE: &str = "AKIARETIREDKEY0003";

fn access_policy(bucket: &str, lock: bool) -> Value {
    let actions = match lock {
        true => vec!["s3:GetObject", "s3:PutObject", "s3:ListBucket"],
        false => vec!["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"],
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

fn key_status(key: &str, status: StatusType) -> Action { Action::UpdateAccessKey { user: BUCKET.to_owned(), key: key.to_owned(), status } }

#[rstest]
#[case::writable(false)]
#[case::locked(true)]
fn a_share_policy_is_scoped_to_its_bucket_and_lock_removes_delete_and_tag_operations(#[case] lock: bool) {
    assert_eq!(policy(BUCKET, lock), access_policy(BUCKET, lock));
}

#[rstest]
#[case::fresh(None, false, false, vec![
    Action::CreateBucket { bucket: BUCKET.to_owned() },
    Action::CreateUser { user: BUCKET.to_owned() },
    Action::CreateAccessKey { user: BUCKET.to_owned() },
    Action::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }
])]
#[case::bucket_alone(None, true, false, vec![
    Action::CreateUser { user: BUCKET.to_owned() },
    Action::CreateAccessKey { user: BUCKET.to_owned() },
    Action::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }
])]
#[case::identity_alone(
    Some(keys([(CURRENT, StatusType::Active)], Some(access_policy(BUCKET, false)))),
    false, false,
    vec![Action::CreateBucket { bucket: BUCKET.to_owned() }]
)]
#[case::current(
    Some(keys([(CURRENT, StatusType::Active), (INACTIVE, StatusType::Inactive)], Some(access_policy(BUCKET, false)))),
    true, false, vec![]
)]
#[case::missing_key(
    Some(keys([], Some(access_policy(BUCKET, false)))),
    true, false, vec![Action::CreateAccessKey { user: BUCKET.to_owned() }]
)]
#[case::inactive_key(
    Some(keys([(CURRENT, StatusType::Inactive)], Some(access_policy(BUCKET, false)))),
    true, false, vec![key_status(CURRENT, StatusType::Active)]
)]
#[case::missing_policy(
    Some(keys([(CURRENT, StatusType::Active)], None)),
    true, false, vec![Action::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }]
)]
#[case::wrong_policy_bucket(
    Some(keys([(CURRENT, StatusType::Active)], Some(access_policy("other-files", false)))),
    true, false, vec![Action::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, false) }]
)]
#[case::rotation_and_lock(
    Some(keys([(CURRENT, StatusType::Inactive), (OLD, StatusType::Active), (INACTIVE, StatusType::Inactive)], Some(access_policy(BUCKET, false)))),
    true, true, vec![
        key_status(CURRENT, StatusType::Active),
        Action::PutUserPolicy { user: BUCKET.to_owned(), policy: access_policy(BUCKET, true) },
        Action::ConfirmAccess { user: BUCKET.to_owned() },
        key_status(OLD, StatusType::Inactive)
    ]
)]
#[case::already_active_replacement(
    Some(keys([(CURRENT, StatusType::Active), (OLD, StatusType::Active)], Some(access_policy(BUCKET, false)))),
    true, false, vec![Action::ConfirmAccess { user: BUCKET.to_owned() }, key_status(OLD, StatusType::Inactive)]
)]
fn replacement_access_is_established_before_old_keys_are_retired(
    #[case] user: Option<Identity>,
    #[case] bucket: bool,
    #[case] lock: bool,
    #[case] expected: Vec<Action>,
) -> Result<(), NEVec<SharesError>> {
    let observed = Objects { bucket: bucket.then(Configuration::default), user };
    assert_eq!(plan(BUCKET, Some((CURRENT, BucketPolicy { lock, ..BucketPolicy::default() })), &observed)?, expected, "{observed:?}");
    Ok(())
}

#[test]
fn retiring_a_share_retracts_its_access_and_keeps_independent_bucket_configuration() -> Result<(), Box<dyn std::error::Error>> {
    let native_rule = LifecycleRule::builder()
        .id("archive-uploads")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("archive/").build())
        .expiration(LifecycleExpiration::builder().days(90).build())
        .build()?;
    let managed_rule = LifecycleRule::builder()
        .id("zirbana-expire")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("").build())
        .expiration(LifecycleExpiration::builder().days(14).build())
        .build()?;
    let private = json!({
        "Sid": "Analytics", "Effect": "Allow", "Principal": { "AWS": "arn:aws:iam::111122223333:role/analytics" },
        "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{BUCKET}/archive/*")
    });
    let public = json!({
        "Sid": "ZirbanaPublicRead", "Effect": "Allow", "Principal": "*",
        "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{BUCKET}/*")
    });
    let minimum = TransitionDefaultMinimumObjectSize::VariesByStorageClass;
    let bucket = Configuration {
        policy: Some(json!({ "Version": "2012-10-17", "Statement": [private, public] })),
        lifecycle: Some(GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(vec![managed_rule, native_rule.clone()])).transition_default_minimum_object_size(minimum.clone()).build()),
    };
    let user = keys([(CURRENT, StatusType::Active), (OLD, StatusType::Active), (INACTIVE, StatusType::Inactive)], None);
    let expected = [
        key_status(CURRENT, StatusType::Inactive),
        key_status(OLD, StatusType::Inactive),
        Action::PutBucketPolicy { bucket: BUCKET.to_owned(), policy: json!({ "Version": "2012-10-17", "Statement": [private] }) },
        Action::PutBucketLifecycleConfiguration { bucket: BUCKET.to_owned(), lifecycle: BucketLifecycleConfiguration::builder().rules(native_rule).build()?, minimum: Some(minimum) },
    ];
    let observed = Objects { bucket: Some(bucket), user: Some(user) };
    assert_matches!(plan(BUCKET, None, &observed), Ok(got) if got == expected, "{expected:?}");
    Ok(())
}

#[test]
fn unowned_anonymous_access_and_unrepresentable_expiry_are_reported_together() {
    let days = Days(NonZero::<u64>::MIN.saturating_add(i32::MAX.cast_unsigned().into()));
    let policy = json!({
        "Version": "2012-10-17",
        "Statement": {
            "Sid": "ForeignRead", "Effect": "Allow", "Principal": { "AWS": ["*"] },
            "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{BUCKET}/*")
        }
    });
    let observed = Objects { bucket: Some(Configuration { policy: Some(policy), lifecycle: None }), user: None };
    let request = BucketPolicy { expire: Some(days), ..BucketPolicy::default() };
    assert_matches!(
        plan(BUCKET, Some((CURRENT, request)), &observed),
        Err(errors) if matches!(
            errors.split_first(),
            (SharesError::PublicPolicy { bucket }, [SharesError::Expiry { bucket: expiry, days: held }])
                if bucket == BUCKET && expiry == BUCKET && *held == days
        )
    );
    let malformed = Objects { bucket: Some(Configuration { policy: Some(json!({ "Version": "2012-10-17" })), lifecycle: None }), user: None };
    assert_matches!(
        plan(BUCKET, Some((CURRENT, BucketPolicy::default())), &malformed),
        Err(errors) if matches!(errors.split_first(), (SharesError::Incomplete { call: Call::Seaweedfs { action: "GetBucketPolicy", share }, field: "Statement" }, []) if share == BUCKET)
    );
}
