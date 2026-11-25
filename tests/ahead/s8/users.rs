//! Valkey users and SeaweedFS identities (slice S8 of `docs/research/phase-06-plan.md`, section 04.8): the rules each cache, kv, and stream
//! share's user takes, what a plan does for each user of one Valkey instance over what `ACL GETUSER` read, and the IAM calls a plan makes for
//! each bucket share of one SeaweedFS instance over what `HeadBucket`, `GetUser`, and `ListAccessKeys` read, written before the slice's code
//! from decisions 262, 278 to 281, 461, 469, 484, 493, 544, and 545 of `DESIGN.md` section 16.
//!
//! Interface these tests are written against, beside slice S7's `zirbana_planner::share`:
//! - `zirbana_planner::share::Grant::{Prefix, Stream}`, deriving `Debug`, `Clone`, `Copy`, `PartialEq`, and `Eq`: the rules of decision 279,
//!   which a `cache()` and a `kv()` share take (decision 484), and those of decision 280, which a `stream()` share takes
//! - `zirbana_planner::share::rules(grant: Grant, user: &str, password: &SecretString) -> Vec<String>`: the arguments of `ACL SETUSER` after
//!   its name, the user first, the password written as the lowercase hex of its SHA-256
//! - `zirbana_planner::share::User::{Current, Stale, Off}`, deriving `Debug`, `Clone`, `Copy`, `PartialEq`, and `Eq`: a user `ACL GETUSER`
//!   holds on under its grant's rules and its record's password alone, one on under other rules or another password, and one set `off`
//! - `zirbana_planner::share::Keyed<'keyed> { spelling: &'keyed str, grant: Grant }`: a user a request wants, by its spelling (decision 271)
//! - `zirbana_planner::share::Acl::{Set { user: String, grant: Grant }, Off { user: String }, Save}`, deriving `Debug`, `Clone`, `PartialEq`,
//!   and `Eq`: `ACL SETUSER` of `rules`, `ACL SETUSER <user> off`, and `ACL SAVE`
//! - `zirbana_planner::share::users(wanted: &[Keyed<'_>], observed: &BTreeMap<String, User>) -> Vec<Acl>`: the steps of one instance's users,
//!   `observed` holding each user its record holds or a request wants that `ACL GETUSER` found, a spelling it lacks read as no user
//! - `zirbana_planner::share::Kept<'kept> { spelling: &'kept str, key: &'kept str }`: a bucket share a request wants, by its spelling, with the
//!   access key id its record holds
//! - `zirbana_planner::share::Objects { bucket: bool, user: Option<BTreeSet<String>> }`, deriving `Debug`, `Clone`, and `Default`: whether an
//!   admin-signed `HeadBucket` answered 200, and where `GetUser` found the identity, each access key id `ListAccessKeys` lists of it
//! - `zirbana_planner::share::Call::{CreateBucket { bucket }, CreateUser { user }, CreateAccessKey { user }, PutUserPolicy { user }, Retire {
//!   user }}`, each field a `String`, deriving `Debug`, `Clone`, `PartialEq`, and `Eq`, `Retire` sent as `SetUserStatus Status=Inactive`
//! - `zirbana_planner::share::calls(wanted: &[Kept<'_>], observed: &BTreeMap<String, Objects>) -> Vec<Call>`: the calls of one instance's
//!   bucket shares, each share's in the order decision 281 makes them
//!
//! A share's user, bucket, and identity take its spelling: `portfolio.cache` is user `portfolio_cache` and `portfolio.files` is bucket and
//! identity `portfolio-files` (decision 271). Constant left to the code: `FIRST`, the rules `ACL SETUSER` takes before the decisions' own. These
//! rows state decision 38 of `docs/BRIEF.md` as it stands, Valkey streams serving `stream()`, and a changed store of the design round on a
//! stream's store replaces the rows of `Grant::Stream` alone. Tested live in `live-tests/tests/shares_of_valkey_and_seaweedfs.rs`, described in
//! this suite's report. This file reads as it does once it sits at `tests/src/users.rs` with `mod users;` in `tests/src/lib.rs`.

use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::btree_map;
use proptest::option;
use proptest::prelude::{Just, ProptestConfig, Strategy, prop_assert, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use secrecy::SecretString;
use zirbana_planner::share::{Acl, Call, Grant, Kept, Keyed, Objects, User, calls, rules, users};

/// Rules `ACL SETUSER` takes before decision 279's and 280's own, which they write as a line of a fresh ACL file: `#` adds a password to those a
/// user holds, and `reset` flushes those with every other rule and sets the user `off` (`valkey@9.2.0:src/acl.c:1804-1820`, `:1860-1870`), so a
/// user set again over a stale password with the decisions' rules alone logs in with both; no decision spells it.
const FIRST: &[&str] = &["reset"];

/// A cache share's password, 32 letters and digits written by hand as decision 286 draws it.
const CACHE: &str = "Hq3Zt8Wm1Rk6Vx0Bn5Lp2Dy7Cf4Gs9Ja";

/// The SHA-256 of `CACHE` in lowercase hex, which `printf '%s' <CACHE> | shasum -a 256` printed.
const CACHE_HASH: &str = "#1cef5cdbe426a9ae9e3afdc7e6f7e6d46af8f62a7ba2e51e93879992a81bb1b4";

/// A stream share's password, written by hand.
const STREAM: &str = "u7Ke2Nb9Xq4Ws1Mz6Rd3Ht8Pv0Ly5FcA";

/// The SHA-256 of `STREAM` in lowercase hex, which `printf '%s' <STREAM> | shasum -a 256` printed.
const STREAM_HASH: &str = "#30588c4d048220ad4a25348c9e1d5910b7100402a7cf6e941afcd8a5825438a9";

/// A bucket share's access key id in its record, 32 letters and digits written by hand.
const KEY: &str = "R4mW8tZq2Nc6Yb0Hx3Kd7Lp1Vs5Gf9Ja";

/// Another access key id `ListAccessKeys` lists, one no record holds.
const OTHER: &str = "B9xT2kQ7wM4nZ1cV8rH5dL0pS6gF3jYa";

// --- [RULES]

/// Decisions 279, 280, and 484: a cache share and a kv share are each a user on its prefix `n:` and its channels `&n:*` with every command but
/// the admin and dangerous ones and with `INFO`, a stream share a user on its key `n` and its keys `n:*` with its stream, `SET`, `GET`, `DELEX`,
/// `PING`, and `INFO` alone and no channel, each over the SHA-256 of its own password.
#[rstest]
#[case::cache_share(
    Grant::Prefix,
    "portfolio_cache",
    CACHE,
    &["on", CACHE_HASH, "resetkeys", "~portfolio_cache:*", "resetchannels", "&portfolio_cache:*", "+@all", "-@admin", "-@dangerous", "+info"]
)]
#[case::kv_share_under_another_password(
    Grant::Prefix,
    "portfolio_sessions",
    STREAM,
    &["on", STREAM_HASH, "resetkeys", "~portfolio_sessions:*", "resetchannels", "&portfolio_sessions:*", "+@all", "-@admin", "-@dangerous", "+info"]
)]
#[case::stream_share(
    Grant::Stream,
    "portfolio_events",
    STREAM,
    &["on", STREAM_HASH, "resetkeys", "~portfolio_events", "~portfolio_events:*", "resetchannels", "-@all", "+@connection", "+@stream", "+set", "+get", "+delex", "+ping", "+info"]
)]
fn a_users_rules_are_its_grants_over_its_passwords_hash(#[case] grant: Grant, #[case] user: &str, #[case] password: &str, #[case] decided: &[&str]) {
    let want = [user].into_iter().chain(FIRST.iter().copied()).chain(decided.iter().copied()).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(rules(grant, user, &SecretString::from(password)), want, "`ACL SETUSER` of {grant:?} for `{user}`");
}

// --- [USERS]

/// A user a request wants under this grant.
fn keyed(spelling: &'static str, grant: Grant) -> Keyed<'static> { Keyed { spelling, grant } }

/// What `ACL GETUSER` found of these users.
fn found(users: &[(&str, User)]) -> BTreeMap<String, User> { users.iter().map(|(user, state)| ((*user).to_owned(), *state)).collect() }

/// `ACL SETUSER` of a user's rules under this grant.
fn set(user: &str, grant: Grant) -> Acl { Acl::Set { user: user.to_owned(), grant } }

/// `ACL SETUSER <user> off`.
fn off(user: &str) -> Acl { Acl::Off { user: user.to_owned() } }

/// Asserts that a plan of users makes each change of `want` and no other, in any order, and ends with `ACL SAVE` where it makes one and holds
/// none where it makes none, under decision 262's "every change of a share user ends with `ACL SAVE`".
#[track_caller]
fn assert_saved(got: &[Acl], want: &[Acl], context: &str) {
    let changes = got.iter().filter(|step| **step != Acl::Save).collect::<Vec<_>>();
    let same = changes.len() == want.len() && want.iter().all(|step| changes.contains(&step));
    let saved = if want.is_empty() { got.is_empty() } else { got.last() == Some(&Acl::Save) };
    assert!(same && saved, "{context}\n  got:  {got:?}\n  want: {want:?} then `ACL SAVE`");
}

/// Decisions 262, 278, 461, and 493: a wanted user takes what its ACL lacks, made where `ACL GETUSER` finds none, as after a recreate uploads
/// the file of decision 493 over the saved one, set again where it is stale or `off`, under its own grant, and nothing where it is current.
#[rstest]
#[case::cache_user_missing(keyed("portfolio_cache", Grant::Prefix), &[], &[set("portfolio_cache", Grant::Prefix)])]
#[case::stream_user_missing(keyed("portfolio_events", Grant::Stream), &[], &[set("portfolio_events", Grant::Stream)])]
#[case::current(keyed("portfolio_cache", Grant::Prefix), &[("portfolio_cache", User::Current)], &[])]
#[case::stale(keyed("portfolio_events", Grant::Stream), &[("portfolio_events", User::Stale)], &[set("portfolio_events", Grant::Stream)])]
#[case::off_and_asked_again(keyed("portfolio_sessions", Grant::Prefix), &[("portfolio_sessions", User::Off)], &[set("portfolio_sessions", Grant::Prefix)])]
fn a_wanted_user_takes_what_its_acl_lacks(#[case] wanted: Keyed<'static>, #[case] observed: &[(&str, User)], #[case] want: &[Acl]) {
    let context = format!("`{}` over {observed:?}", wanted.spelling);
    assert_saved(&users(&[wanted], &found(observed)), want, &context);
}

/// Decision 278: a user its record holds and no request asks is set `off`, current or stale, and takes nothing where it is `off` already, no step
/// touching its keys.
#[rstest]
#[case::current(User::Current, &[off("old_cache")])]
#[case::stale(User::Stale, &[off("old_cache")])]
#[case::off_already(User::Off, &[])]
fn a_user_no_request_asks_is_set_off(#[case] state: User, #[case] want: &[Acl]) { assert_saved(&users(&[], &found(&[("old_cache", state)])), want, &format!("`old_cache` {state:?}")); }

/// Decisions 278, 461, and 493, every user of one instance in one plan: a user made, one set again, one current, and one set `off`, each taking
/// its own step alone, with one `ACL SAVE` after them all at the least.
#[test]
fn users_wanted_and_retired_plan_together() {
    let wanted = [keyed("blog_cache", Grant::Prefix), keyed("shop_cache", Grant::Prefix), keyed("portfolio_cache", Grant::Prefix)];
    let observed = found(&[("shop_cache", User::Off), ("portfolio_cache", User::Current), ("old_cache", User::Stale)]);
    assert_saved(&users(&wanted, &observed), &[set("blog_cache", Grant::Prefix), set("shop_cache", Grant::Prefix), off("old_cache")], "four users of one instance");
}

// --- [BUCKETS]

/// A bucket share a request wants, with `KEY` in its record.
fn kept(spelling: &'static str) -> Kept<'static> { Kept { spelling, key: KEY } }

/// What `HeadBucket`, `GetUser`, and `ListAccessKeys` read of one share whose identity stands: whether its bucket answered, and the key ids its
/// identity lists.
fn listing(bucket: bool, keys: &[&str]) -> Objects { Objects { bucket, user: Some(keys.iter().map(|key| (*key).to_owned()).collect()) } }

/// What `HeadBucket` and `GetUser` read of one share whose identity is missing: whether its bucket answered.
fn bare(bucket: bool) -> Objects { Objects { bucket, user: None } }

/// The four calls of decision 281 that make a share's identity once its bucket stands.
fn identity(user: &str) -> Vec<Call> { vec![Call::CreateUser { user: user.to_owned() }, Call::CreateAccessKey { user: user.to_owned() }, Call::PutUserPolicy { user: user.to_owned() }] }

/// Decisions 281 and 545 with gap 04.8 row 04: a wanted bucket share takes what was read missing, its bucket before its identity since
/// `s3.configure` and IAM check no bucket, then its user, its key, and its policy, and nothing where its bucket answers and its identity lists
/// its record's key.
#[rstest]
#[case::nothing_read(None, [vec![Call::CreateBucket { bucket: "portfolio-files".to_owned() }], identity("portfolio-files")].concat())]
#[case::nothing_found(Some(bare(false)), [vec![Call::CreateBucket { bucket: "portfolio-files".to_owned() }], identity("portfolio-files")].concat())]
#[case::bucket_alone(Some(bare(true)), identity("portfolio-files"))]
#[case::identity_without_its_bucket(Some(listing(false, &[KEY])), vec![Call::CreateBucket { bucket: "portfolio-files".to_owned() }])]
#[case::bucket_and_identity_listing_its_key(Some(listing(true, &[KEY])), vec![])]
#[case::its_key_beside_another(Some(listing(true, &[OTHER, KEY])), vec![])]
fn a_wanted_bucket_share_takes_what_was_read_missing_in_order(#[case] observed: Option<Objects>, #[case] want: Vec<Call>) {
    let context = format!("`portfolio-files` over {observed:?}");
    let observed = observed.map(|objects| ("portfolio-files".to_owned(), objects)).into_iter().collect();
    assert_eq!(calls(&[kept("portfolio-files")], &observed), want, "{context}");
}

/// Decisions 278 and 545: a bucket share no request asks retires its identity where `GetUser` finds it, and never deletes its bucket or its
/// objects, taking nothing where no identity stands.
#[rstest]
#[case::identity_and_bucket(listing(true, &[KEY]), vec![Call::Retire { user: "old-files".to_owned() }])]
#[case::identity_without_its_key(listing(true, &[]), vec![Call::Retire { user: "old-files".to_owned() }])]
#[case::bucket_alone(bare(true), vec![])]
#[case::nothing(Objects::default(), vec![])]
fn a_bucket_share_no_request_asks_retires_its_identity_and_keeps_its_bucket(#[case] observed: Objects, #[case] want: Vec<Call>) {
    let context = format!("`old-files` over {observed:?}");
    assert_eq!(calls(&[], &BTreeMap::from([("old-files".to_owned(), observed)])), want, "{context}");
}

/// Rank of a call among one share's calls in decision 281's order.
fn rank(call: &Call) -> u8 {
    match call {
        Call::CreateBucket { .. } => 0,
        Call::CreateUser { .. } => 1,
        Call::CreateAccessKey { .. } => 2,
        Call::PutUserPolicy { .. } => 3,
        Call::Retire { .. } => 4,
    }
}

/// The share a call touches, a bucket and its identity sharing one spelling.
fn subject(call: &Call) -> &str {
    match call {
        Call::CreateBucket { bucket: name } | Call::CreateUser { user: name } | Call::CreateAccessKey { user: name } | Call::PutUserPolicy { user: name } | Call::Retire { user: name } => name,
    }
}

/// Decisions 278, 281, and 545, every bucket share of one instance in one plan: a fresh share, one whose bucket alone stands, one whole, and one
/// retired, each taking its own calls in its own order.
#[test]
fn bucket_shares_wanted_and_retired_plan_together() {
    let observed = BTreeMap::from([("shop-files".to_owned(), bare(true)), ("portfolio-files".to_owned(), listing(true, &[KEY])), ("old-files".to_owned(), listing(true, &[OTHER]))]);
    let got = calls(&[kept("blog-files"), kept("shop-files"), kept("portfolio-files")], &observed);
    let mine = |share: &str| got.iter().filter(|call| subject(call) == share).cloned().collect::<Vec<_>>();
    let want = [
        ("blog-files", [vec![Call::CreateBucket { bucket: "blog-files".to_owned() }], identity("blog-files")].concat()),
        ("shop-files", identity("shop-files")),
        ("portfolio-files", vec![]),
        ("old-files", vec![Call::Retire { user: "old-files".to_owned() }]),
    ];
    let wrong = want.iter().filter(|(share, expected)| mine(share) != *expected).collect::<Vec<_>>();
    assert!(wrong.is_empty() && got.len() == 8, "each share's calls in decision 281's order: {got:?}");
}

// --- [PROPERTIES]

/// What a generated user is: wanted under a grant or not, and what `ACL GETUSER` found of it, if anything.
type Seeded = (Option<Grant>, Option<User>);

/// Users of one instance by spelling, one to six, each wanted or not and found in any state or not at all.
fn instance_users() -> impl Strategy<Value = BTreeMap<String, Seeded>> {
    let grant = option::of(prop_oneof![Just(Grant::Prefix), Just(Grant::Stream)]);
    let state = option::of(prop_oneof![Just(User::Current), Just(User::Stale), Just(User::Off)]);
    btree_map("[a-z]{1,4}_[a-z]{1,4}", (grant, state), 1..=6)
}

/// What one bucket share's reads are: nothing, its bucket alone, or its bucket and an identity listing its record's key.
fn bucket_reads() -> impl Strategy<Value = Option<Objects>> { option::of(prop_oneof![Just(Objects::default()), Just(bare(true)), Just(listing(true, &[KEY]))]) }

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 262, 278, 461, and 493 over any users of one instance: a wanted user is never set `off` and an unwanted one never set, each
    /// user takes one change at most, a plan that changes anything ends with `ACL SAVE`, and a second plan over what the first left takes nothing.
    #[test]
    fn a_second_plan_of_users_takes_nothing(seeded in instance_users()) {
        let wanted = seeded.iter().filter_map(|(spelling, (grant, _))| grant.map(|grant| Keyed { spelling, grant })).collect::<Vec<_>>();
        let observed = seeded.iter().filter_map(|(spelling, (_, state))| state.map(|state| (spelling.clone(), state))).collect::<BTreeMap<_, _>>();
        let first = users(&wanted, &observed);
        let changed = first.iter().filter_map(|step| match step {
            Acl::Set { user, grant } => Some((user.clone(), Some(*grant))),
            Acl::Off { user } => Some((user.clone(), None)),
            Acl::Save => None,
        }).collect::<Vec<_>>();
        for (user, grant) in &changed {
            let asked = seeded.get(user).and_then(|(asked, _)| *asked);
            prop_assert_eq!(asked, *grant, "`{}` set under its own grant where wanted and `off` where not: {:?}", user, first);
        }
        prop_assert_eq!(changed.iter().map(|(user, _)| user).collect::<BTreeSet<_>>().len(), changed.len(), "one change per user: {:?}", first);
        prop_assert!(changed.is_empty() == first.is_empty() && (first.is_empty() || first.last() == Some(&Acl::Save)), "`ACL SAVE` last: {:?}", first);
        let mut after = observed.clone();
        for (user, grant) in changed {
            after.insert(user, if grant.is_some() { User::Current } else { User::Off });
        }
        prop_assert_eq!(users(&wanted, &after), Vec::new(), "after {:?}", first);
    }

    /// Decisions 281 and 545 over any wanted bucket shares of one instance: each share's calls run its bucket, its user, its key, then its policy,
    /// and a second plan over what the first made takes nothing.
    #[test]
    fn a_second_plan_of_bucket_shares_takes_nothing(seeded in btree_map("[a-z]{1,4}-[a-z]{1,4}", bucket_reads(), 1..=4)) {
        let wanted = seeded.keys().map(|spelling| Kept { spelling, key: KEY }).collect::<Vec<_>>();
        let observed = seeded.iter().filter_map(|(spelling, read)| read.clone().map(|read| (spelling.clone(), read))).collect::<BTreeMap<_, _>>();
        let first = calls(&wanted, &observed);
        for spelling in seeded.keys() {
            let mine = first.iter().filter(|call| subject(call) == spelling).collect::<Vec<_>>();
            prop_assert!(mine.is_sorted_by_key(|call| rank(call)) && mine.iter().all(|call| rank(call) < 4), "`{}` in decision 281's order: {:?}", spelling, mine);
        }
        let mut after = observed.clone();
        for call in &first {
            let held = after.entry(subject(call).to_owned()).or_default();
            match call {
                Call::CreateBucket { .. } => held.bucket = true,
                Call::CreateUser { .. } => held.user = Some(BTreeSet::new()),
                Call::CreateAccessKey { .. } => {
                    held.user.get_or_insert_default().insert(KEY.to_owned());
                }
                Call::PutUserPolicy { .. } | Call::Retire { .. } => {}
            }
        }
        prop_assert_eq!(calls(&wanted, &after), Vec::new(), "after {:?}", first);
    }
}
