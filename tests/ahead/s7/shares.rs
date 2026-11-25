//! Database shares in the store's record (slice S7 of `docs/research/phase-06-plan.md`): the password each role of a database share takes,
//! kept where the record holds it and drawn where it lacks it, and a structure folder changed over a database its server already holds
//! refused by name, written before the slice's code from its decisions alone.
//!
//! Interface these tests are written against:
//! - `zirbana_store::Wanted<'wanted> { spelling: &'wanted str, structure: Option<&'wanted str> }`: a database share a command wants on one
//!   instance, by its spelling inside PostgreSQL (decisions 271 and 446), and the hash `structure_hash` gives over its request's document form
//!   and folder where the request states `structure` (decisions 363 and 462)
//! - `zirbana_store::Changed { instance: Name, share: String }`, deriving `Debug`, `PartialEq`, `Eq`, `PartialOrd`, and `Ord`: a share whose
//!   structure changed over a database its server holds, refused by name until step 04 builds the diff tool (decision 337), named as `Lost`
//!   names an instance (decision 456)
//! - `zirbana_store::shared<R: CryptoRng>(record: &Record, instance: &Name, wanted: &[Wanted<'_>], made: &BTreeSet<String>, random: R) ->
//!   Result<Record, NEVec<Changed>>`: the record a command writes before it creates the shares of `instance`, where `made` holds each
//!   database `pg_database` of that instance lists (decision 277)
//!
//! A share's passwords sit in its record by role name, `<spelling>` and, where its request states `structure`, `<spelling>_owner`, as the
//! store's golden `tests/fixtures/store-full.json` holds them (decisions 328, 329, and 455). Owed elsewhere: whether the record keeps a share
//! no app asks once it is retired, what a fresh structured share's record holds before its folder's transaction commits, and a database the
//! server holds for a share the record lacks, each left open by the decisions and named in this suite's report. Tested live in
//! `live-tests/tests/database_share_holds_its_grants.rs`: each statement of decisions 277, 329, and 330 read back, the folder of decision 337,
//! a retired role refused at login (decisions 278 and 463), and a login through `PgBouncer` (decision 494). This file reads as it does once it
//! sits at `tests/src/shares.rs` with `mod shares;` in `tests/src/lib.rs`.

use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use proptest::collection::btree_map;
use proptest::option;
use proptest::prelude::{ProptestConfig, Strategy, any, prop_assert, prop_assert_eq, proptest};
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use rstest::rstest;
use secrecy::ExposeSecret as _;
use zirbana_store::{Changed, Instance, Record, Share, Wanted, shared};
use zirbana_types::{Generated, Name, Refusal};

/// PostgreSQL's password in every record, 32 letters and digits written by hand as decision 286 draws it.
const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

/// A share's runtime role's password, written by hand.
const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

/// A share's migrator's password, written by hand.
const THREE: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";

/// Valkey's default user's password, written by hand.
const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

/// One structure hash: the SHA-256 of no bytes, as `printf '' | shasum -a 256` prints it.
const FIRST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Another: the SHA-256 of `abc`, the test vector of FIPS 180-2 appendix B.1.
const SECOND: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("refused as changed: {0:?}")]
    Changed(NEVec<Changed>),
    #[error("no instance `postgres` in the record")]
    Missing,
}

/// The instance every case makes its shares on, PostgreSQL's derived instance (decision 270).
fn postgres() -> Result<Name, Refusal> { Name::try_new("postgres") }

/// A share's record of these role passwords by role name and this structure hash.
fn share(roles: &[(&str, &str)], structure: Option<&str>) -> Share {
    Share { secrets: roles.iter().map(|(role, text)| ((*role).to_owned(), (*text).into())).collect(), structure: structure.map(str::to_owned) }
}

/// The record of `postgres` holding its password, its server's and pooler's loopback ports, and these shares by spelling, beside `valkey-cache`
/// holding its password and port and no share.
fn record(shares: Vec<(&str, Share)>) -> Result<Record, Refusal> {
    let held = Instance {
        secrets: BTreeMap::from([(Generated::Password, ONE.into())]),
        ports: BTreeMap::from([(5432, 49153), (6432, 49154)]),
        shares: shares.into_iter().map(|(spelling, share)| (spelling.to_owned(), share)).collect(),
    };
    let cache = Instance { secrets: BTreeMap::from([(Generated::Password, FIVE.into())]), ports: BTreeMap::from([(6379, 49155)]), shares: BTreeMap::new() };
    Ok(Record { instances: BTreeMap::from([(postgres()?, held), (Name::try_new("valkey-cache")?, cache)]) })
}

/// The share `portfolio_db` its record holds: its runtime role's and its migrator's passwords, and this structure hash.
fn portfolio(structure: Option<&str>) -> (&'static str, Share) { ("portfolio_db", share(&[("portfolio_db", TWO), ("portfolio_db_owner", THREE)], structure)) }

/// The share `shop_db` its record holds: its one role's password, and this structure hash.
fn shop(structure: Option<&str>) -> (&'static str, Share) { ("shop_db", share(&[("shop_db", TWO)], structure)) }

/// A wanted database share.
const fn wanted<'wanted>(spelling: &'wanted str, structure: Option<&'wanted str>) -> Wanted<'wanted> { Wanted { spelling, structure } }

/// What `shared` gives on `postgres` with a fixed seed, `made` holding these databases.
fn shared_of(held: &Record, wanted: &[Wanted<'_>], made: &[&str]) -> Result<Result<Record, NEVec<Changed>>, Refusal> {
    Ok(shared(held, &postgres()?, wanted, &made.iter().map(|database| (*database).to_owned()).collect(), StdRng::seed_from_u64(337)))
}

/// An instance's shares with each password as its text, the one form in which two compare, since a kept secret compares with nothing.
type Plain = BTreeMap<String, (BTreeMap<String, String>, Option<String>)>;

/// An instance's shares, ports, and own secrets with each password as its text.
fn whole(instance: &Instance) -> (Plain, BTreeMap<u16, u16>, BTreeMap<Generated, String>) {
    (plain(instance), instance.ports.clone(), instance.secrets.iter().map(|(secret, text)| (*secret, text.expose_secret().to_owned())).collect())
}

/// An instance's shares in the one form in which two compare.
fn plain(instance: &Instance) -> Plain {
    let texts = |share: &Share| share.secrets.iter().map(|(role, text)| (role.clone(), text.expose_secret().to_owned())).collect();
    instance.shares.iter().map(|(spelling, share)| (spelling.clone(), (texts(share), share.structure.clone()))).collect()
}

/// The instance `postgres` of a record, its absence a failure of the case.
fn found(record: &Record) -> Result<&Instance, Failure> { record.instances.get(&postgres()?).ok_or(Failure::Missing) }

/// Whether a password is drawn as decision 286 draws it: 32 letters and digits.
fn drawn_form(text: &str) -> bool { text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_alphanumeric()) }

/// The roles a share takes: its spelling, and its migrator `<spelling>_owner` where its request states `structure` (decisions 328 and 329).
fn roles(spelling: &str, structured: bool) -> BTreeSet<String> { [Some(spelling.to_owned()), structured.then(|| format!("{spelling}_owner"))].into_iter().flatten().collect() }

// --- [ACCEPTED]

/// Decisions 337 and 462: a share whose request's hash equals the one its record holds, over a database its server holds, keeps its record
/// whole, each password and the hash, since its roles already log in with them.
#[rstest]
#[case::structure_unchanged(vec![portfolio(Some(FIRST))], wanted("portfolio_db", Some(FIRST)))]
#[case::no_structure_unchanged(vec![shop(None)], wanted("shop_db", None))]
fn a_share_unchanged_over_its_database_keeps_its_record(#[case] held: Vec<(&str, Share)>, #[case] want: Wanted<'_>) -> Result<(), Failure> {
    let before = record(held)?;
    let after = shared_of(&before, slice::from_ref(&want), &[want.spelling])?.map_err(Failure::Changed)?;
    assert_eq!(plain(found(&after)?), plain(found(&before)?), "`{}` over a database its server holds", want.spelling);
    Ok(())
}

/// Decisions 286, 328, 329, and 337: a share whose server holds no database of its spelling takes a password for each of its roles, each one
/// its record holds kept and each it lacks drawn, whatever structure its record held, since its database is made fresh and its folder applied
/// there; a database no share asks for, the queue's of decision 300, adds no share.
#[rstest]
#[case::fresh_without_structure(vec![], wanted("shop_db", None), &[], &[])]
#[case::fresh_with_structure(vec![], wanted("portfolio_db", Some(FIRST)), &[], &[])]
#[case::beside_a_database_no_share_asks(vec![], wanted("shop_db", None), &["queue"], &[])]
#[case::structure_changed_over_a_dropped_database(
    vec![portfolio(Some(FIRST))],
    wanted("portfolio_db", Some(SECOND)),
    &[],
    &[("portfolio_db", TWO), ("portfolio_db_owner", THREE)]
)]
#[case::structure_gained_on_a_fresh_database(vec![shop(None)], wanted("shop_db", Some(FIRST)), &[], &[("shop_db", TWO)])]
fn a_share_on_a_fresh_database_takes_a_password_for_each_role(#[case] held: Vec<(&str, Share)>, #[case] want: Wanted<'_>, #[case] made: &[&str], #[case] kept: &[(&str, &str)]) -> Result<(), Failure> {
    let after = shared_of(&record(held)?, slice::from_ref(&want), made)?.map_err(Failure::Changed)?;
    let shares = plain(found(&after)?);
    assert_eq!(shares.keys().map(String::as_str).collect::<Vec<_>>(), [want.spelling], "one share of each wanted spelling, made holding {made:?}");
    let texts = shares.get(want.spelling).map(|(texts, _)| texts.clone()).unwrap_or_default();
    assert_eq!(texts.keys().cloned().collect::<BTreeSet<_>>(), roles(want.spelling, want.structure.is_some()), "a password for each role of `{}`", want.spelling);
    let held = kept.iter().map(|(role, text)| ((*role).to_owned(), (*text).to_owned())).collect::<BTreeMap<_, _>>();
    let changed = held.iter().filter(|(role, text)| texts.get(*role) != Some(*text)).collect::<Vec<_>>();
    assert!(changed.is_empty(), "each held password kept: {changed:?}");
    let unformed = texts.iter().filter(|(role, text)| !held.contains_key(*role) && !drawn_form(text)).collect::<Vec<_>>();
    assert!(unformed.is_empty(), "each lacked password drawn as decision 286 draws it: {unformed:?}");
    let all = texts.values().cloned().chain([ONE, FIVE].map(str::to_owned)).collect::<BTreeSet<_>>();
    assert_eq!(all.len(), texts.len() + 2, "each password its own, apart from the record's others: {texts:?}");
    Ok(())
}

// --- [REFUSED]

/// Decision 337: a share whose structure changed over a database its server holds is refused by its spelling and its instance, whether its
/// hash changed, its request gained `structure`, or its request dropped it, every such share refused together, and a share whose structure
/// changed over a database the server no longer holds, or that held its structure, refused by none.
#[rstest]
#[case::hash_changed(vec![portfolio(Some(FIRST))], vec![wanted("portfolio_db", Some(SECOND))], &["portfolio_db"], &["portfolio_db"])]
#[case::structure_gained(vec![shop(None)], vec![wanted("shop_db", Some(FIRST))], &["shop_db"], &["shop_db"])]
#[case::structure_dropped(vec![portfolio(Some(FIRST))], vec![wanted("portfolio_db", None)], &["portfolio_db"], &["portfolio_db"])]
#[case::every_changed_share_together(
    vec![
        ("a_db", share(&[("a_db", TWO), ("a_db_owner", THREE)], Some(FIRST))),
        ("b_db", share(&[("b_db", TWO)], None)),
        ("c_db", share(&[("c_db", TWO), ("c_db_owner", THREE)], Some(FIRST))),
        ("d_db", share(&[("d_db", TWO), ("d_db_owner", THREE)], Some(FIRST))),
    ],
    vec![wanted("a_db", Some(SECOND)), wanted("b_db", Some(FIRST)), wanted("c_db", Some(FIRST)), wanted("d_db", Some(SECOND))],
    &["a_db", "b_db", "c_db"],
    &["a_db", "b_db"]
)]
fn a_structure_changed_over_its_database_is_refused_by_name(#[case] held: Vec<(&str, Share)>, #[case] want: Vec<Wanted<'_>>, #[case] made: &[&str], #[case] refused: &[&str]) -> Result<(), Failure> {
    let got = shared_of(&record(held)?, &want, made)?.map(|_| ()).map_err(|changed| {
        let mut named = changed.into_iter().collect::<Vec<_>>();
        named.sort();
        named
    });
    let named = refused.iter().map(|share| Ok(Changed { instance: postgres()?, share: (*share).to_owned() })).collect::<Result<Vec<_>, Refusal>>()?;
    assert_eq!(got, Err(named), "each changed share named once, in any order, made holding {made:?}");
    Ok(())
}

// --- [PROPERTIES]

/// Wanted database shares by spelling: the hash of each, the passwords its record holds, and whether its server holds its database.
type Wants = BTreeMap<String, (Option<String>, Option<(String, String)>, bool)>;

/// A share's spelling inside PostgreSQL, `<app>_<key>` as decision 271 writes a private request's owner text, and its request: its hash where
/// it states `structure`, the runtime and migrator passwords its record holds where it holds the share, and whether its server holds its
/// database, which it does only for a share the record holds at the hash its request still gives.
fn shares() -> impl Strategy<Value = Wants> {
    let texts = ("[A-Za-z0-9]{32}", "[A-Za-z0-9]{32}");
    btree_map("[a-z][a-z0-9-]{0,5}_[a-z][a-z0-9]{0,5}", (option::of("[0-9a-f]{64}"), option::of(texts), any::<bool>()), 1..=4).prop_map(|shares| {
        shares
            .into_iter()
            .map(|(spelling, (hash, held, made))| {
                let made = made && held.is_some();
                (spelling, (hash, held, made))
            })
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 286, 328, 329, 337, and 455, under any wanted database shares none of which changed over its database: each share takes a
    /// password for each of its roles and no other, each its record held unchanged and each it lacked drawn as 32 letters and digits, no two
    /// alike, a share over its database keeps the hash its record held, and the instance's own password and ports and every other instance
    /// stay as they were, since a stage declares only what it decides.
    #[test]
    fn every_share_keeps_what_is_held_and_draws_what_is_lacked(wants in shares(), seed in any::<u64>()) {
        let held = wants.iter().filter_map(|(spelling, (hash, held, _))| {
            held.as_ref().map(|(runtime, owner)| {
                let passwords = [Some((spelling.clone(), runtime.as_str())), hash.as_ref().map(|_| (format!("{spelling}_owner"), owner.as_str()))].into_iter().flatten();
                (spelling.as_str(), Share { secrets: passwords.map(|(role, text)| (role, text.into())).collect(), structure: hash.clone() })
            })
        });
        let before = record(held.collect())?;
        let want = wants.iter().map(|(spelling, (hash, _, _))| wanted(spelling, hash.as_deref())).collect::<Vec<_>>();
        let made = wants.iter().filter(|(_, (_, _, made))| *made).map(|(spelling, _)| spelling.clone()).collect::<BTreeSet<_>>();
        let after = shared(&before, &postgres()?, &want, &made, StdRng::seed_from_u64(seed)).map_err(Failure::Changed)?;
        let (one, other) = (found(&after)?, found(&before)?);
        prop_assert_eq!(plain(one).keys().cloned().collect::<BTreeSet<_>>(), wants.keys().cloned().collect::<BTreeSet<_>>(), "a share of each wanted spelling");
        let mut every = BTreeSet::from([ONE.to_owned(), FIVE.to_owned()]);
        for (spelling, (hash, held, made)) in &wants {
            let (texts, structure) = plain(one).get(spelling).cloned().unwrap_or_default();
            prop_assert_eq!(texts.keys().cloned().collect::<BTreeSet<_>>(), roles(spelling, hash.is_some()), "the roles of `{}`", spelling);
            let kept = held.iter().flat_map(|(runtime, owner)| [(spelling.clone(), runtime.clone()), (format!("{spelling}_owner"), owner.clone())]);
            let kept = kept.filter(|(role, _)| texts.contains_key(role)).collect::<BTreeMap<_, _>>();
            let changed = kept.iter().filter(|(role, text)| texts.get(*role) != Some(*text)).collect::<Vec<_>>();
            prop_assert!(changed.is_empty(), "`{}` keeps each held password: {:?}", spelling, changed);
            prop_assert!(texts.iter().all(|(role, text)| kept.contains_key(role) || drawn_form(text)), "`{}` draws each lacked one as decision 286 does: {:?}", spelling, texts);
            prop_assert!(!*made || structure == *hash, "`{}` over its database keeps its hash: {:?}", spelling, structure);
            every.extend(texts.into_values());
        }
        prop_assert_eq!(every.len(), 2 + wants.iter().map(|(spelling, (hash, _, _))| roles(spelling, hash.is_some()).len()).sum::<usize>(), "no two passwords alike");
        let ((_, ports, secrets), (_, held_ports, held_secrets)) = (whole(one), whole(other));
        prop_assert_eq!((ports, secrets), (held_ports, held_secrets), "the instance's own ports and password");
        let cache = Name::try_new("valkey-cache")?;
        prop_assert_eq!(after.instances.get(&cache).map(whole), before.instances.get(&cache).map(whole), "every other instance");
    }
}
