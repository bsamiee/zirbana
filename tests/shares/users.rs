use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use nonempty_collections::NEVec;
use redis::acl::Rule;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana_plan::BucketPolicy;
use zirbana_shares::SharesError;
use zirbana_shares::seaweedfs::{Action, Configuration, Identity, Kept, Objects, actions, policy};
use zirbana_shares::valkey::{Access, Acl, Held, rules, users};

#[derive(Debug, Clone, Copy)]
enum Seen {
    Current,
    Stale,
    Off,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const KEY: &str = "R4mW8tZq2Nc6Yb0Hx3Kd7Lp1Vs5Gf9Ja";

const OTHER: &str = "B9xT2kQ7wM4nZ1cV8rH5dL0pS6gF3jYa";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listing(bucket: bool, keys: &[(&str, StatusType)], stated: Option<Value>) -> Objects {
    Objects { bucket: bucket.then(Configuration::default), user: Some(Identity { keys: keys.iter().map(|(key, status)| ((*key).to_owned(), status.clone())).collect(), policy: stated }) }
}

// --- [VALKEY]

#[test]
fn a_users_rules_grant_its_prefix_over_the_sha_256_of_its_password() {
    let commands = vec![
        Rule::AddCategory("all".to_owned()),
        Rule::RemoveCategory("admin".to_owned()),
        Rule::RemoveCategory("dangerous".to_owned()),
        Rule::RemoveCommand("scan".to_owned()),
        Rule::RemoveCommand("randomkey".to_owned()),
        Rule::RemoveCommand("dbsize".to_owned()),
        Rule::RemoveCommand("pubsub".to_owned()),
        Rule::RemoveCommand("client|tracking".to_owned()),
        Rule::RemoveCommand("function".to_owned()),
        Rule::RemoveCommand("script|flush".to_owned()),
        Rule::RemoveCommand("script|kill".to_owned()),
        Rule::AddCommand("info".to_owned()),
    ];
    let want = Held {
        flags: vec![Rule::On],
        passwords: vec![Rule::AddHashedPass("1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4".to_owned())],
        commands,
        keys: vec![Rule::Pattern("portfolio_cache:*".to_owned())],
        channels: vec![Rule::Channel("portfolio_cache:*".to_owned())],
        selectors: Vec::new(),
        databases: "db=0".to_owned(),
        roles: Vec::new(),
    };
    assert_eq!(rules("portfolio_cache", &SecretString::from("Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja")), want, "the rules `ACL GETUSER` of Valkey 9.2.0 reads back");
}

#[rstest]
#[case::every_state(
    &["blog_cache", "shop_cache", "portfolio_cache", "cart_cache", "blog_cache"],
    &[("shop_cache", Seen::Off), ("portfolio_cache", Seen::Current), ("cart_cache", Seen::Stale), ("old_cache", Seen::Stale), ("idle_cache", Seen::Current), ("gone_cache", Seen::Off)],
    &[
        Acl { user: "blog_cache".to_owned(), access: Access::Set },
        Acl { user: "cart_cache".to_owned(), access: Access::Set },
        Acl { user: "gone_cache".to_owned(), access: Access::Delete },
        Acl { user: "idle_cache".to_owned(), access: Access::Delete },
        Acl { user: "old_cache".to_owned(), access: Access::Delete },
        Acl { user: "shop_cache".to_owned(), access: Access::Set },
    ]
)]
#[case::nothing_to_change(&["portfolio_cache"], &[("portfolio_cache", Seen::Current)], &[])]
fn each_user_not_current_is_set_and_each_unasked_user_is_deleted(#[case] wanted: &[&str], #[case] observed: &[(&str, Seen)], #[case] want: &[Acl]) {
    let (password, other) = (SecretString::from("Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja"), SecretString::from("B9xT2kQ7wM4nZ1cV8rH5dL0pS6gF3jYa"));
    let held = |user: &str, seen: Seen| match seen {
        Seen::Current => rules(user, &password),
        Seen::Stale => rules(user, &other),
        Seen::Off => Held { flags: vec![Rule::Off], ..rules(user, &password) },
    };
    let stated = wanted.iter().map(|&user| (user, &password)).collect::<Vec<_>>();
    let got = users(&stated, &observed.iter().map(|&(user, seen)| (user.to_owned(), held(user, seen))).collect());
    assert_eq!(got, want, "{wanted:?} over {observed:?}, one change per user in the order of their names");
}

// --- [SEAWEEDFS]

#[rstest]
#[case::unlocked(false, &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"])]
#[case::locked(true, &["s3:GetObject", "s3:PutObject", "s3:ListBucket"])]
fn a_bucket_shares_policy_reaches_its_own_bucket_alone_and_a_locked_one_deletes_and_tags_nothing(#[case] lock: bool, #[case] allowed: &[&str]) {
    let want = json!({
        "Version": "2012-10-17",
        "Statement": [{ "Effect": "Allow", "Action": allowed, "Resource": ["arn:aws:s3:::portfolio-files", "arn:aws:s3:::portfolio-files/*"] }],
    });
    assert_eq!(policy("portfolio-files", lock), want, "`portfolio-files` and its objects alone, lock {lock}");
}

#[rstest]
#[case::nothing_observed(
    None,
    false,
    vec![
        Action::CreateBucket { bucket: "portfolio-files".to_owned() },
        Action::CreateUser { user: "portfolio-files".to_owned() },
        Action::CreateAccessKey { user: "portfolio-files".to_owned() },
        Action::PutUserPolicy { user: "portfolio-files".to_owned(), policy: policy("portfolio-files", false) },
    ]
)]
#[case::bucket_alone(
    Some(Objects { bucket: Some(Configuration::default()), user: None }),
    false,
    vec![
        Action::CreateUser { user: "portfolio-files".to_owned() },
        Action::CreateAccessKey { user: "portfolio-files".to_owned() },
        Action::PutUserPolicy { user: "portfolio-files".to_owned(), policy: policy("portfolio-files", false) },
    ]
)]
#[case::its_key_absent(Some(listing(true, &[], Some(policy("portfolio-files", false)))), false, vec![Action::CreateAccessKey { user: "portfolio-files".to_owned() }])]
#[case::its_key_inactive(
    Some(listing(true, &[(KEY, StatusType::Inactive)], Some(policy("portfolio-files", false)))),
    false,
    vec![Action::UpdateAccessKey { user: "portfolio-files".to_owned(), key: KEY.to_owned(), status: StatusType::Active }]
)]
#[case::policy_of_another_bucket(
    Some(listing(true, &[(KEY, StatusType::Active)], Some(policy("old-files", false)))),
    false,
    vec![Action::PutUserPolicy { user: "portfolio-files".to_owned(), policy: policy("portfolio-files", false) }]
)]
#[case::unlocked_policy_where_lock_is_asked(
    Some(listing(true, &[(KEY, StatusType::Active)], Some(policy("portfolio-files", false)))),
    true,
    vec![Action::PutUserPolicy { user: "portfolio-files".to_owned(), policy: policy("portfolio-files", true) }]
)]
#[case::another_key_active_beside_an_inactive_one(
    Some(listing(true, &[(KEY, StatusType::Active), (OTHER, StatusType::Active), ("Q1wE2rT3yU4iO5pA6sD7fG8hJ9kL0zXc", StatusType::Inactive)], Some(policy("portfolio-files", false)))),
    false,
    vec![Action::UpdateAccessKey { user: "portfolio-files".to_owned(), key: OTHER.to_owned(), status: StatusType::Inactive }]
)]
fn a_wanted_bucket_share_takes_what_was_observed_missing_in_order(#[case] observed: Option<Objects>, #[case] lock: bool, #[case] want: Vec<Action>) -> Result<(), NEVec<SharesError>> {
    let context = format!("`portfolio-files`, lock {lock}, over {observed:?}");
    let observed = observed.map(|objects| ("portfolio-files".to_owned(), objects)).into_iter().collect();
    assert_eq!(actions(&[Kept { spelling: "portfolio-files", key: KEY, policy: BucketPolicy { lock, ..BucketPolicy::default() } }], &observed)?, want, "{context}");
    Ok(())
}

#[test]
fn a_bucket_share_no_request_asks_retires_its_active_keys_and_keeps_its_bucket() -> Result<(), NEVec<SharesError>> {
    let observed = BTreeMap::from([("old-files".to_owned(), listing(true, &[(KEY, StatusType::Active), (OTHER, StatusType::Inactive)], Some(policy("old-files", false))))]);
    assert_eq!(actions(&[], &observed)?, vec![Action::UpdateAccessKey { user: "old-files".to_owned(), key: KEY.to_owned(), status: StatusType::Inactive }], "the active key alone, and no bucket call");
    Ok(())
}
