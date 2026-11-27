use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana_planner::share::{Acl, Call, Identity, Kept, Objects, User, calls, policy, rules, users};

// --- [CONSTANTS] -----------------------------------------------------------------------

const KEY: &str = "R4mW8tZq2Nc6Yb0Hx3Kd7Lp1Vs5Gf9Ja";

const OTHER: &str = "B9xT2kQ7wM4nZ1cV8rH5dL0pS6gF3jYa";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listing(bucket: bool, keys: &[(&str, bool)], stated: Option<Value>) -> Objects {
    Objects { bucket, user: Some(Identity { keys: keys.iter().map(|(key, active)| ((*key).to_owned(), *active)).collect(), policy: stated }) }
}

// --- [VALKEY]

#[test]
fn a_users_rules_grant_its_prefix_over_the_sha_256_of_its_password() {
    let want = ["on", "#1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4", "~portfolio_cache:*", "&portfolio_cache:*", "+@all", "-@admin", "-@dangerous", "+info"];
    assert_eq!(rules("portfolio_cache", &SecretString::from("Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja")), want.map(str::to_owned), "the rules `ACL GETUSER` of Valkey 9.2.0 reads back");
}

#[rstest]
#[case::every_state(
    &["blog_cache", "shop_cache", "portfolio_cache", "cart_cache", "blog_cache"],
    &[("shop_cache", User::Off), ("portfolio_cache", User::Current), ("cart_cache", User::Stale), ("old_cache", User::Stale), ("idle_cache", User::Current), ("gone_cache", User::Off)],
    &[
        Acl::Set { user: "blog_cache".to_owned() },
        Acl::Set { user: "shop_cache".to_owned() },
        Acl::Set { user: "cart_cache".to_owned() },
        Acl::Off { user: "old_cache".to_owned() },
        Acl::Off { user: "idle_cache".to_owned() },
    ]
)]
#[case::nothing_to_change(&["portfolio_cache"], &[("portfolio_cache", User::Current), ("gone_cache", User::Off)], &[])]
fn each_user_not_current_is_set_each_unasked_user_is_set_off_and_a_change_ends_in_one_save(#[case] wanted: &[&str], #[case] observed: &[(&str, User)], #[case] want: &[Acl]) {
    let saving = |step: &&Acl| match step {
        Acl::Save => true,
        Acl::Set { user: _ } | Acl::Off { user: _ } => false,
    };
    let got = users(wanted, &observed.iter().map(|(user, state)| ((*user).to_owned(), *state)).collect());
    let (saves, changes): (Vec<&Acl>, Vec<&Acl>) = got.iter().partition(saving);
    let each = changes.len() == want.len() && want.iter().all(|step| changes.contains(&step));
    let ended = saves.len() == usize::from(!want.is_empty()) && got.last().is_none_or(|step| saving(&step));
    assert!(each && ended, "{wanted:?} over {observed:?}\n  got:  {got:?}\n  want: {want:?} then one `ACL SAVE`");
}

// --- [SEAWEEDFS]

#[test]
fn a_bucket_shares_policy_reaches_its_own_bucket_alone() {
    let want = json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Effect": "Allow",
            "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"],
            "Resource": ["arn:aws:s3:::portfolio-files", "arn:aws:s3:::portfolio-files/*"],
        }],
    });
    assert_eq!(policy("portfolio-files"), want, "`portfolio-files` and its objects alone");
}

#[rstest]
#[case::nothing_observed(
    None,
    vec![
        Call::CreateBucket { bucket: "portfolio-files".to_owned() },
        Call::CreateUser { user: "portfolio-files".to_owned() },
        Call::CreateAccessKey { user: "portfolio-files".to_owned() },
        Call::PutUserPolicy { user: "portfolio-files".to_owned() },
    ]
)]
#[case::bucket_alone(
    Some(Objects { bucket: true, user: None }),
    vec![Call::CreateUser { user: "portfolio-files".to_owned() }, Call::CreateAccessKey { user: "portfolio-files".to_owned() }, Call::PutUserPolicy { user: "portfolio-files".to_owned() }]
)]
#[case::its_key_absent(Some(listing(true, &[], Some(policy("portfolio-files")))), vec![Call::CreateAccessKey { user: "portfolio-files".to_owned() }])]
#[case::its_key_inactive(Some(listing(true, &[(KEY, false)], Some(policy("portfolio-files")))), vec![Call::Enable { user: "portfolio-files".to_owned(), key: KEY.to_owned() }])]
#[case::policy_of_another_bucket(Some(listing(true, &[(KEY, true)], Some(policy("old-files")))), vec![Call::PutUserPolicy { user: "portfolio-files".to_owned() }])]
#[case::another_key_active_beside_an_inactive_one(
    Some(listing(true, &[(KEY, true), (OTHER, true), ("Q1wE2rT3yU4iO5pA6sD7fG8hJ9kL0zXc", false)], Some(policy("portfolio-files")))),
    vec![Call::Retire { user: "portfolio-files".to_owned(), key: OTHER.to_owned() }]
)]
fn a_wanted_bucket_share_takes_what_was_observed_missing_in_order(#[case] observed: Option<Objects>, #[case] want: Vec<Call>) {
    let context = format!("`portfolio-files` over {observed:?}");
    let observed = observed.map(|objects| ("portfolio-files".to_owned(), objects)).into_iter().collect();
    assert_eq!(calls(&[Kept { spelling: "portfolio-files", key: KEY }], &observed), want, "{context}");
}

#[test]
fn a_bucket_share_no_request_asks_retires_its_active_keys_and_keeps_its_bucket() {
    let observed = BTreeMap::from([("old-files".to_owned(), listing(true, &[(KEY, true), (OTHER, false)], Some(policy("old-files"))))]);
    assert_eq!(calls(&[], &observed), vec![Call::Retire { user: "old-files".to_owned(), key: KEY.to_owned() }], "the active key alone, and no bucket call");
}
