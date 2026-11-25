//! Valkey users and SeaweedFS identities (slice S8 of `docs/research/phase-06-plan.md`, section 04.8): the rules each cache and kv share's user
//! takes, what a plan does for each user of one Valkey instance over what `ACL GETUSER` read, the IAM and S3 calls a plan makes for each bucket
//! share of one SeaweedFS instance over what `HeadBucket`, `GetUser`, `ListAccessKeys`, and `GetUserPolicy` read, and the secrets the store
//! keeps for each, written before the slice's code from decisions 262, 278, 279, 281, 286, 461, 484, 493, 537, 544, and 545 of `DESIGN.md`
//! section 16.
//!
//! Interface beside slice S7's `zirbana_planner::share`:
//! - `rules(user: &str, password: &SecretString) -> Vec<String>`: the arguments of `ACL SETUSER`, the user first and its password as the
//!   lowercase hex of its SHA-256
//! - `User::{Current, Stale, Off}`: a user `ACL GETUSER` holds on under its rules and its record's password alone, on under others, or `off`
//! - `Acl::{Set { user }, Off { user }, Save}` and `users(wanted: &[&str], observed: &BTreeMap<String, User>) -> Vec<Acl>`
//! - `Kept { spelling, key }`, the record's access key id beside its spelling; `Objects { bucket: bool, user: Option<Identity> }` and `Identity {
//!   keys: BTreeMap<String, bool>, policy: Option<Value> }`, each key by its id with whether `ListAccessKeys` reads it `Active`
//! - `Call::{CreateBucket { bucket }, CreateUser { user }, CreateAccessKey { user }, Enable { user, key }, PutUserPolicy { user }, Retire { user,
//!   key }}`, `Enable` and `Retire` sent as `UpdateAccessKey` (decision 545), and `calls(wanted: &[Kept<'_>], observed) -> Vec<Call>`
//! - `zirbana_store::Holds::{Login, Migrated, Key}` of `Asked`, `Key` drawing `access-key-id` and `secret-access-key` (decision 537)
//!
//! A share's user, bucket, and identity take its spelling: `portfolio.cache` is user `portfolio_cache` and `portfolio.files` is bucket and
//! identity `portfolio-files` (decision 271). A stream's store is a log in PostgreSQL (`research/work-model.md`, round four), so no stream user
//! is planned here. Tested live in `live-tests/tests/shares_of_valkey_and_seaweedfs.rs`.

use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::btree_map;
use proptest::option;
use proptest::prelude::{Just, ProptestConfig, Strategy as _, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use zirbana_planner::share::{Acl, Call, Identity, Kept, Objects, User, calls, policy, rules, users};
use zirbana_store::{Asked, Holds, Instance, Record, shared};
use zirbana_types::{Name, Refusal};

/// A cache share's password, 32 letters and digits written by hand as decision 286 draws it.
const CACHE: &str = "Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja";

/// The SHA-256 of `CACHE` in lowercase hex, which `printf '%s' <CACHE> | shasum -a 256` printed, and `ACL GETUSER` of Valkey 9.2.0 read back.
const CACHE_HASH: &str = "#1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4";

/// Another share's password, written by hand.
const SESSIONS: &str = "u7Ke2Nb9Xq4Ws1Mz6Rd3Ht8Pv0Ly5FcA";

/// The SHA-256 of `SESSIONS` in lowercase hex, which `printf '%s' <SESSIONS> | shasum -a 256` printed.
const SESSIONS_HASH: &str = "#30588c4d048220ad4a25348c9e1d5910b7100402a7cf6e941afcd8a5825438a9";

/// A bucket share's access key id in its record, 32 letters and digits written by hand.
const KEY: &str = "R4mW8tZq2Nc6Yb0Hx3Kd7Lp1Vs5Gf9Ja";

/// Another access key id `ListAccessKeys` lists, one no record holds.
const OTHER: &str = "B9xT2kQ7wM4nZ1cV8rH5dL0pS6gF3jYa";

// --- [RULES]

/// Decisions 279 and 484: a cache share and a kv share are each a user on its prefix `n:` and its channels `&n:*` with every command but the
/// admin and dangerous ones and with `INFO`, over the SHA-256 of its own password, in the order and form `ACL GETUSER` read them back.
#[rstest]
#[case::cache_share("portfolio_cache", CACHE, CACHE_HASH)]
#[case::kv_share_under_another_password("portfolio_sessions", SESSIONS, SESSIONS_HASH)]
fn a_users_rules_are_its_grants_over_its_passwords_hash(#[case] user: &str, #[case] password: &str, #[case] hash: &str) {
    let (keys, channels) = (format!("~{user}:*"), format!("&{user}:*"));
    let want = ["on", hash, &keys, &channels, "+@all", "-@admin", "-@dangerous", "+info"];
    assert_eq!(rules(user, &SecretString::from(password)), want.map(str::to_owned), "the rules of `{user}` as `ACL GETUSER` of Valkey 9.2.0 read them back");
}

// --- [USERS]

/// What `ACL GETUSER` found of these users.
fn found(users: &[(&str, User)]) -> BTreeMap<String, User> { users.iter().map(|(user, state)| ((*user).to_owned(), *state)).collect() }

/// `ACL SETUSER` of a user's rules.
fn set(user: &str) -> Acl { Acl::Set { user: user.to_owned() } }

/// `ACL SETUSER <user> off`.
fn off(user: &str) -> Acl { Acl::Off { user: user.to_owned() } }

/// Asserts that a plan of users makes each change of `want` and no other, in any order, and ends with `ACL SAVE` where it makes one and holds
/// none where it makes none, under decision 262's "every change of a share user ends with `ACL SAVE`".
#[track_caller]
fn assert_saved(got: &[Acl], want: &[Acl], context: &str) {
    let changes = got.iter().filter(|step| **step != Acl::Save).collect::<Vec<_>>();
    let same = changes.len() == want.len() && want.iter().all(|step| changes.contains(&step));
    let saved = if want.is_empty() { got.is_empty() } else { got.last() == Some(&Acl::Save) && got.len() == want.len() + 1 };
    assert!(same && saved, "{context}\n  got:  {got:?}\n  want: {want:?} then one `ACL SAVE`");
}

/// Decisions 262, 278, 461, and 493: a wanted user takes its rules where `ACL GETUSER` finds none, as after a recreate uploads the file of
/// decision 493 over the saved one, where it is stale, and where it is `off`, and nothing where it is current.
#[rstest]
#[case::missing(&[], &[set("portfolio_cache")])]
#[case::current(&[("portfolio_cache", User::Current)], &[])]
#[case::stale(&[("portfolio_cache", User::Stale)], &[set("portfolio_cache")])]
#[case::off_and_asked_again(&[("portfolio_cache", User::Off)], &[set("portfolio_cache")])]
fn a_wanted_user_takes_what_its_acl_lacks(#[case] observed: &[(&str, User)], #[case] want: &[Acl]) {
    assert_saved(&users(&["portfolio_cache"], &found(observed)), want, &format!("`portfolio_cache` over {observed:?}"));
}

/// Decision 278: a user its record holds and no request asks is set `off`, current or stale, and takes nothing where it is `off` already.
#[rstest]
#[case::current(User::Current, &[off("old_cache")])]
#[case::stale(User::Stale, &[off("old_cache")])]
#[case::off_already(User::Off, &[])]
fn a_user_no_request_asks_is_set_off(#[case] state: User, #[case] want: &[Acl]) { assert_saved(&users(&[], &found(&[("old_cache", state)])), want, &format!("`old_cache` {state:?}")); }

/// Decisions 278, 461, and 493, every user of one instance in one plan: a user made, one set again, one current, and one set `off`, each taking
/// its own step alone, with one `ACL SAVE` after them all.
#[test]
fn users_wanted_and_retired_plan_together() {
    let observed = found(&[("shop_cache", User::Off), ("portfolio_cache", User::Current), ("old_cache", User::Stale)]);
    assert_saved(&users(&["blog_cache", "shop_cache", "portfolio_cache"], &observed), &[set("blog_cache"), set("shop_cache"), off("old_cache")], "four users of one instance");
}

// --- [BUCKETS]

/// A bucket share a request wants, with `KEY` in its record.
fn kept(spelling: &'static str) -> Kept<'static> { Kept { spelling, key: KEY } }

/// What was read of one share whose identity stands: whether its bucket answered, each key with whether it is active, and its policy.
fn listing(bucket: bool, keys: &[(&str, bool)], policy: Option<Value>) -> Objects {
    Objects { bucket, user: Some(Identity { keys: keys.iter().map(|(key, active)| ((*key).to_owned(), *active)).collect(), policy }) }
}

/// What was read of one share whose identity is missing: whether its bucket answered.
fn bare(bucket: bool) -> Objects { Objects { bucket, user: None } }

/// The three calls of decision 281 that make a share's identity once its bucket stands.
fn identity(user: &str) -> Vec<Call> { vec![Call::CreateUser { user: user.to_owned() }, Call::CreateAccessKey { user: user.to_owned() }, Call::PutUserPolicy { user: user.to_owned() }] }

/// `CreateBucket` of `bucket`.
fn bucket(bucket: &str) -> Call { Call::CreateBucket { bucket: bucket.to_owned() } }

/// `UpdateAccessKey` of `key` of `user` to `Inactive`.
fn retire(user: &str, key: &str) -> Call { Call::Retire { user: user.to_owned(), key: key.to_owned() } }

/// Decision 281: an identity's policy allows the object calls of reading, writing, deleting, listing, and tagging on its bucket alone, as the
/// phase 06 plan refresh's run of section 05.3 row 05 sent it, with `s3:DeleteObject` beside them.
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
    assert_eq!(policy("portfolio-files"), want, "decision 281: `portfolio-files` and its objects alone");
}

/// Decisions 281 and 545 with gap 04.8 row 04: a wanted bucket share takes what was read missing, its bucket before its identity since IAM checks
/// no bucket, then its user, its record's key, made where it is missing and enabled where it is inactive, and its policy where it holds another
/// or none, and retires each other active key of its identity, which no record holds.
#[rstest]
#[case::nothing_read(None, [vec![bucket("portfolio-files")], identity("portfolio-files")].concat())]
#[case::nothing_found(Some(bare(false)), [vec![bucket("portfolio-files")], identity("portfolio-files")].concat())]
#[case::bucket_alone(Some(bare(true)), identity("portfolio-files"))]
#[case::identity_without_its_bucket(Some(listing(false, &[(KEY, true)], Some(policy("portfolio-files")))), vec![bucket("portfolio-files")])]
#[case::whole(Some(listing(true, &[(KEY, true)], Some(policy("portfolio-files")))), vec![])]
#[case::identity_without_its_key(Some(listing(true, &[], Some(policy("portfolio-files")))), vec![Call::CreateAccessKey { user: "portfolio-files".to_owned() }])]
#[case::its_key_inactive(
    Some(listing(true, &[(KEY, false)], Some(policy("portfolio-files")))),
    vec![Call::Enable { user: "portfolio-files".to_owned(), key: KEY.to_owned() }]
)]
#[case::identity_without_its_policy(Some(listing(true, &[(KEY, true)], None)), vec![Call::PutUserPolicy { user: "portfolio-files".to_owned() }])]
#[case::policy_of_another_bucket(Some(listing(true, &[(KEY, true)], Some(policy("old-files")))), vec![Call::PutUserPolicy { user: "portfolio-files".to_owned() }])]
#[case::another_key_active(Some(listing(true, &[(OTHER, true), (KEY, true)], Some(policy("portfolio-files")))), vec![retire("portfolio-files", OTHER)])]
#[case::another_key_inactive(Some(listing(true, &[(OTHER, false), (KEY, true)], Some(policy("portfolio-files")))), vec![])]
fn a_wanted_bucket_share_takes_what_was_read_missing_in_order(#[case] observed: Option<Objects>, #[case] want: Vec<Call>) {
    let context = format!("`portfolio-files` over {observed:?}");
    let observed = observed.map(|objects| ("portfolio-files".to_owned(), objects)).into_iter().collect();
    assert_eq!(calls(&[kept("portfolio-files")], &observed), want, "{context}");
}

/// Decisions 278 and 545: a bucket share no request asks retires each active key of its identity, and never deletes its bucket or its objects,
/// taking nothing where no key is active or no identity stands.
#[rstest]
#[case::identity_and_bucket(listing(true, &[(KEY, true)], None), vec![retire("old-files", KEY)])]
#[case::two_keys_active(listing(true, &[(KEY, true), (OTHER, true)], None), vec![retire("old-files", OTHER), retire("old-files", KEY)])]
#[case::retired_already(listing(true, &[(KEY, false)], None), vec![])]
#[case::identity_without_a_key(listing(true, &[], None), vec![])]
#[case::bucket_alone(bare(true), vec![])]
#[case::nothing(Objects::default(), vec![])]
fn a_bucket_share_no_request_asks_retires_its_keys_and_keeps_its_bucket(#[case] observed: Objects, #[case] want: Vec<Call>) {
    let context = format!("`old-files` over {observed:?}");
    assert_eq!(calls(&[], &BTreeMap::from([("old-files".to_owned(), observed)])), want, "{context}");
}

/// The share a call touches, a bucket and its identity sharing one spelling.
fn subject(call: &Call) -> &str {
    match call {
        Call::CreateBucket { bucket: name }
        | Call::CreateUser { user: name }
        | Call::CreateAccessKey { user: name }
        | Call::Enable { user: name, key: _ }
        | Call::PutUserPolicy { user: name }
        | Call::Retire { user: name, key: _ } => name,
    }
}

/// Decisions 278, 281, and 545, every bucket share of one instance in one plan: a fresh share, one whose bucket alone stands, one whole, and one
/// retired, each taking its own calls in its own order.
#[test]
fn bucket_shares_wanted_and_retired_plan_together() {
    let observed = BTreeMap::from([
        ("shop-files".to_owned(), bare(true)),
        ("portfolio-files".to_owned(), listing(true, &[(KEY, true)], Some(policy("portfolio-files")))),
        ("old-files".to_owned(), listing(true, &[(OTHER, true)], Some(policy("old-files")))),
    ]);
    let got = calls(&[kept("blog-files"), kept("shop-files"), kept("portfolio-files")], &observed);
    let mine = |share: &str| got.iter().filter(|call| subject(call) == share).cloned().collect::<Vec<_>>();
    let want = [
        ("blog-files", [vec![bucket("blog-files")], identity("blog-files")].concat()),
        ("shop-files", identity("shop-files")),
        ("portfolio-files", vec![]),
        ("old-files", vec![retire("old-files", OTHER)]),
    ];
    assert!(want.iter().all(|(share, expected)| mine(share) == *expected) && got.len() == 8, "each share's calls in decision 281's order: {got:?}");
}

// --- [STORE]

/// Decisions 281, 286, 463, and 537: a bucket share keeps its key under the words of `Generated`, each half drawn as 32 letters and digits where
/// the record lacks it and kept where it holds it, beside a login's one password under its spelling.
#[test]
fn a_bucket_share_keeps_its_key_by_its_two_words_beside_a_logins_password() -> Result<(), Refusal> {
    let instance = Name::try_new("seaweedfs-object-storage")?;
    let asked = [Asked { spelling: "portfolio-files", holds: Holds::Key }, Asked { spelling: "portfolio_cache", holds: Holds::Login }];
    let once = shared(&Record::default(), &instance, &asked, StdRng::seed_from_u64(537));
    let twice = shared(&once, &instance, &asked, StdRng::seed_from_u64(538));
    let names = |record: &Record| {
        let held = record.instances.get(&instance).map(|held: &Instance| &held.shares);
        held.into_iter()
            .flatten()
            .flat_map(|(spelling, share)| share.secrets.iter().map(move |(name, text)| (spelling.clone(), name.clone(), text.expose_secret().to_owned())))
            .collect::<BTreeSet<_>>()
    };
    let drawn = names(&once);
    let words = drawn.iter().map(|(spelling, name, _)| (spelling.as_str(), name.as_str())).collect::<Vec<_>>();
    assert_eq!(words, [("portfolio-files", "access-key-id"), ("portfolio-files", "secret-access-key"), ("portfolio_cache", "portfolio_cache")], "decision 537's words");
    assert!(drawn.iter().all(|(_, _, text)| text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_alphanumeric())), "decision 286's form: {drawn:?}");
    assert_eq!(names(&twice), drawn, "decision 463: each held secret kept");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 262, 278, 461, and 493 over any users of one instance: a wanted user is never set `off` and an unwanted one never set, each
    /// user takes one change at most, a plan that changes anything ends with one `ACL SAVE`, and a second plan over what the first left takes nothing.
    #[test]
    fn a_second_plan_of_users_takes_nothing(
        seeded in btree_map("[a-z]{1,4}_[a-z]{1,4}", (any::<bool>(), option::of(prop_oneof![Just(User::Current), Just(User::Stale), Just(User::Off)])), 1..=6),
    ) {
        let wanted = seeded.iter().filter(|(_, (asked, _))| *asked).map(|(spelling, _)| spelling.as_str()).collect::<Vec<_>>();
        let observed = seeded.iter().filter_map(|(spelling, (_, state))| state.map(|state| (spelling.clone(), state))).collect::<BTreeMap<_, _>>();
        let first = users(&wanted, &observed);
        let changed = first.iter().filter_map(|step| match step {
            Acl::Set { user } => Some((user.clone(), true)),
            Acl::Off { user } => Some((user.clone(), false)),
            Acl::Save => None,
        }).collect::<Vec<_>>();
        for (user, on) in &changed {
            prop_assert_eq!(seeded.get(user).map(|(asked, _)| *asked), Some(*on), "`{}` set where wanted and `off` where not: {:?}", user, first);
        }
        prop_assert_eq!(changed.iter().map(|(user, _)| user).collect::<BTreeSet<_>>().len(), changed.len(), "one change per user: {:?}", first);
        prop_assert!(changed.is_empty() == first.is_empty() && (first.is_empty() || (first.last() == Some(&Acl::Save) && first.len() == changed.len() + 1)), "one `ACL SAVE` last: {:?}", first);
        let mut after = observed;
        for (user, on) in changed {
            after.insert(user, if on { User::Current } else { User::Off });
        }
        prop_assert_eq!(users(&wanted, &after), Vec::new(), "after {:?}", first);
    }

    /// Decisions 281 and 545 over any wanted bucket shares of one instance: each share's calls run in decision 281's order, and a second plan over
    /// what the first made takes nothing.
    #[test]
    fn a_second_plan_of_bucket_shares_takes_nothing(
        seeded in proptest::collection::vec("[a-z]{1,4}-[a-z]{1,4}".prop_flat_map(|spelling: String| {
            // Its reads: nothing, its bucket alone, or its bucket and an identity whose record's key is active or not, holding its policy or
            // none, beside another key active or not.
            let identity = (any::<bool>(), any::<bool>(), option::of(any::<bool>())).prop_map({
                let spelling = spelling.clone();
                move |(active, policed, other)| listing(true, &[Some((KEY, active)), other.map(|other| (OTHER, other))].into_iter().flatten().collect::<Vec<_>>(), policed.then(|| policy(&spelling)))
            });
            (Just(spelling), option::of(prop_oneof![Just(Objects::default()), Just(bare(true)), identity]))
        }), 1..=4),
    ) {
        let seeded = seeded.into_iter().collect::<BTreeMap<_, _>>();
        let wanted = seeded.keys().map(|spelling| Kept { spelling, key: KEY }).collect::<Vec<_>>();
        let observed = seeded.iter().filter_map(|(spelling, read)| read.clone().map(|read| (spelling.clone(), read))).collect::<BTreeMap<_, _>>();
        let first = calls(&wanted, &observed);
        for spelling in seeded.keys() {
            let mine = first.iter().filter(|call| subject(call) == spelling).collect::<Vec<_>>();
            // Rank of a call among one share's calls in decision 281's order.
            let rank = |call: &&Call| match call {
                Call::CreateBucket { bucket: _ } => 0,
                Call::CreateUser { user: _ } => 1,
                Call::CreateAccessKey { user: _ } => 2,
                Call::Enable { user: _, key: _ } => 3,
                Call::PutUserPolicy { user: _ } => 4,
                Call::Retire { user: _, key: _ } => 5,
            };
            prop_assert!(mine.is_sorted_by_key(rank), "`{}` in decision 281's order: {:?}", spelling, mine);
        }
        let mut after = observed;
        for call in &first {
            let held = after.entry(subject(call).to_owned()).or_default();
            match call {
                Call::CreateBucket { bucket: _ } => held.bucket = true,
                Call::CreateUser { user: _ } => held.user = Some(Identity::default()),
                Call::CreateAccessKey { user: _ } | Call::Enable { user: _, key: _ } => {
                    held.user.get_or_insert_default().keys.insert(KEY.to_owned(), true);
                }
                Call::PutUserPolicy { user } => held.user.get_or_insert_default().policy = Some(policy(user)),
                Call::Retire { user: _, key } => {
                    held.user.get_or_insert_default().keys.insert(key.clone(), false);
                }
            }
        }
        prop_assert_eq!(calls(&wanted, &after), Vec::new(), "after {:?}", first);
    }
}
