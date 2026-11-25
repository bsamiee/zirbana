//! The pure half of the store's file form: where a backend's record and its lock sit, a record read from its bytes, the passwords and keys a
//! command draws for an instance its record lacks and keeps for one it holds, a record lost while a part's volume holds its password, a kept
//! loopback port another process holds, and the hash a development database share's record holds, with no file read, no lock taken, and the
//! random source passed in.
//!
//! Written ahead of its code from decisions 286, 332, 360, 363, 366, 455, 456, 459, and 462 of `DESIGN.md` section 16, its sections 05 and
//! 06.6, `ARCHITECTURE.md` section 02.3, rows 32, 37, 41, and 42 of the ledger of `STANDARD.md` section 03, and section 04.4 of
//! `research/phase-06-plan.md`, then registered with the words those left open: a record holds `instances`, an instance `secrets`, `ports`, and
//! `shares`, a share `secrets` and `structure`, and no version; and the structure hash joins its pieces each behind its length as eight
//! big-endian bytes.
//!
//! Tested in `live-tests/tests/store_keeps_a_record.rs`: the record written at mode 0600 by rename and read back, a missing file read as the
//! empty record, a second command waiting on the lock, and a record lost while Docker holds a volume. Owed elsewhere: a bind of a taken port,
//! the driver's (decision 459); a fixture's credentials, which are never kept (decision 286); a changed structure folder refused by comparing
//! this hash (decision 337); a share retired once no app asks for it (decision 463).

use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use proptest::collection::{btree_map, btree_set};
use proptest::option;
use proptest::prelude::{Just, Strategy, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use rstest::rstest;
use serde_json::Value;
use zirbana_store::{Instance, Lost, Part, Record, Replaced, Secret, Share, decoded, drawn, files, replaced, structure_hash};
use zirbana_types::{Name, Refusal};

/// The full golden record: one PostgreSQL instance holding every field of the record, each at a value that is not empty.
const FULL: &str = include_str!("../fixtures/store-full.json");

/// The golden record after a first draw and before any part starts: three instances holding their secrets alone.
const UNSTARTED: &str = include_str!("../fixtures/store-unstarted.json");

/// A password written by hand, 32 letters and digits as decision 286 draws it: PostgreSQL's in every record.
const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

/// A second, a share's role's password and SeaweedFS's admin key id.
const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

/// A third, a share's migrator's password and SeaweedFS's admin secret.
const THREE: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";

/// A fifth, Valkey's default user's password.
const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

/// SeaweedFS's key-encryption key, 32 bytes as 64 hex digits as decision 286 draws it, by `os.urandom(32).hex()` once.
const KEK: &str = "60d6688fb95be47cfd05eb23309d117443dcc3ae62535540e4a50876bd02eebd";

/// SHA-256 of no bytes, as `printf '' | shasum -a 256` prints it: a hash the full record holds.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The one secret of PostgreSQL and of Valkey, a password.
const PASSWORD: &[(&str, Secret)] = &[("password", Secret::Letters)];

/// The document form of a database request with a structure folder, as decision 363 hashes it.
const FORM: &[u8] = br#"{"extensions":["vector"],"structure":"db"}"#;

/// The first file of that request's structure folder.
const TABLES: (&str, &[u8]) = ("001-tables.sql", b"CREATE TABLE note (id bigint PRIMARY KEY);\n");

/// The second file of that request's structure folder.
const INDEX: (&str, &[u8]) = ("002-index.sql", b"CREATE INDEX note_id ON note (id);\n");

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("refused as lost: {0:?}")]
    Lost(NEVec<Lost>),
    #[error("no instance `{0}` in the record")]
    Missing(Name),
}

/// The volume a part of backend `tools` keeps its data in, a name written by hand for this suite.
fn volume(instance: &str) -> String { format!("zirbana.tools.local.{instance}") }

/// A map of words to text, as an instance's or a share's secrets hold them.
fn words(pairs: &[(&str, &str)]) -> BTreeMap<String, String> { pairs.iter().map(|(word, text)| ((*word).to_owned(), (*text).to_owned())).collect() }

/// An instance's record of these secrets, loopback ports by container port, and shares by spelling.
fn instance(secrets: &[(&str, &str)], ports: &[(u16, u16)], shares: &[(&str, Share)]) -> Instance {
    Instance { secrets: words(secrets), ports: ports.iter().copied().collect(), shares: shares.iter().map(|(spelling, share)| ((*spelling).to_owned(), share.clone())).collect() }
}

/// A backend's record of these instances by name.
fn record<const N: usize>(instances: [(&str, Instance); N]) -> Result<Record, Refusal> {
    Ok(Record { instances: instances.into_iter().map(|(name, instance)| Name::try_new(name).map(|checked| (checked, instance))).collect::<Result<_, _>>()? })
}

/// The database share `portfolio`, its role's and its migrator's passwords, and the hash of its structure.
fn portfolio() -> Share { Share { secrets: words(&[("portfolio", TWO), ("portfolio_owner", THREE)]), structure: Some(EMPTY_SHA256.to_owned()) } }

/// The value of the full golden record.
fn full() -> Result<Record, Refusal> { record([("postgres", instance(&[("password", ONE)], &[(5432, 49153), (6432, 49154)], &[("portfolio", portfolio())]))]) }

/// The value of the unstarted golden record.
fn unstarted() -> Result<Record, Refusal> {
    record([
        ("postgres", instance(&[("password", ONE)], &[], &[])),
        ("seaweedfs", instance(&[("access-key-id", TWO), ("secret-access-key", THREE), ("kek", KEK)], &[], &[])),
        ("valkey-cache", instance(&[("password", FIVE)], &[], &[])),
    ])
}

/// A record of `postgres`, its server's and its pooler's ports as given and its share `portfolio`, beside `valkey-cache` and its ports as given.
fn started(postgres: &[(u16, u16)], cache: &[(u16, u16)]) -> Result<Record, Refusal> {
    record([("postgres", instance(&[("password", ONE)], postgres, &[("portfolio", portfolio())])), ("valkey-cache", instance(&[("password", FIVE)], cache, &[]))])
}

/// `valkey-cache` holding its cache share `shop`, which holds no structure.
fn shop() -> Result<Record, Refusal> {
    /// A fourth password written by hand, the cache share's.
    const FOUR: &str = "Hc3Zu9Ka6Mf0Rx2Lw8Ty5Bq1Np7Ve4Js";
    record([("valkey-cache", instance(&[("password", FIVE)], &[(6379, 49155)], &[("shop", Share { secrets: words(&[("shop", FOUR)]), structure: None })]))])
}

/// `postgres` holding a share with no secret.
fn credentialless() -> Result<Record, Refusal> {
    record([("postgres", instance(&[("password", ONE)], &[(5432, 49153)], &[("portfolio", Share { secrets: BTreeMap::new(), structure: Some(EMPTY_SHA256.to_owned()) })]))])
}

/// The record `drawn` gives with a fixed seed, every refusal a failure of the case.
fn drawn_of(held: &Record, wanted: &[Part<'_>], volumes: &[&str]) -> Result<Record, Failure> {
    drawn(held, wanted, &volumes.iter().map(|name| (*name).to_owned()).collect(), StdRng::seed_from_u64(286)).map_err(Failure::Lost)
}

/// The instance of this name a record holds, its absence a failure of the case.
fn found<'record>(record: &'record Record, name: &str) -> Result<&'record Instance, Failure> {
    let name = Name::try_new(name)?;
    record.instances.get(&name).ok_or(Failure::Missing(name))
}

/// Whether a secret is drawn as decision 286 draws its form: 32 letters and digits, or 32 bytes as 64 lowercase hex digits.
fn follows(secret: &str, form: Secret) -> bool {
    match form {
        Secret::Letters => secret.len() == 32 && secret.bytes().all(|byte| byte.is_ascii_alphanumeric()),
        Secret::Bytes => secret.len() == 64 && secret.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
    }
}

/// Asserts that an instance holds exactly a secret of each word, each drawn in its form as decision 286 draws it, no two alike, and no port
/// and no share, as an instance holds before its first start.
#[track_caller]
fn assert_drawn(instance: &Instance, slots: &[(&str, Secret)], context: &str) {
    let held = instance.secrets.keys().map(String::as_str).collect::<BTreeSet<_>>();
    assert_eq!(held, slots.iter().map(|(word, _)| *word).collect(), "{context}: a secret of each word its member names, and no other");
    for (word, form) in slots {
        let secret = instance.secrets.get(*word);
        assert!(secret.is_some_and(|secret| follows(secret, *form)), "{context}: `{word}` is {secret:?}, not drawn as {form:?}");
    }
    assert_eq!(instance.secrets.values().collect::<BTreeSet<_>>().len(), slots.len(), "{context}: each secret drawn apart: {:?}", instance.secrets);
    assert!(instance.ports.is_empty() && instance.shares.is_empty(), "{context}: no port before a first start and no share: {instance:?}");
}

#[rstest]
#[case::user_scope("/Users/ann/.zirbana", "tools", "/Users/ann/.zirbana/store/tools.json", "/Users/ann/.zirbana/store/tools.lock")]
#[case::hyphenated_backend("/home/ann/.zirbana", "shop-api", "/home/ann/.zirbana/store/shop-api.json", "/home/ann/.zirbana/store/shop-api.lock")]
fn a_backend_s_record_and_its_lock_sit_in_store_of_the_engine_s_folder(#[case] folder: &str, #[case] backend: &str, #[case] file: &str, #[case] lock: &str) -> Result<(), Refusal> {
    assert_eq!(files(Path::new(folder), &Name::try_new(backend)?), [file, lock].map(PathBuf::from), "decision 455, under {folder}");
    Ok(())
}

#[rstest]
#[case::full(FULL, full)]
#[case::unstarted(UNSTARTED, unstarted)]
fn a_golden_record_reads_as_its_value(#[case] golden: &str, #[case] value: fn() -> Result<Record, Refusal>) -> Result<(), Failure> {
    assert_eq!(decoded(golden.as_bytes())?, value()?, "decision 455: each instance's passwords, keys, and ports, and each share's credential");
    Ok(())
}

#[test]
fn the_full_record_is_written_as_the_full_golden_record() -> Result<(), Failure> {
    assert_eq!(serde_json::to_value(full()?)?, serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(FULL))?, "decision 455, compared as JSON");
    Ok(())
}

#[rstest]
#[case::no_instance(|| Ok(Record::default()))]
#[case::an_instance_with_secrets_alone(|| record([("postgres", instance(&[("password", ONE)], &[], &[]))]))]
#[case::a_port_and_no_share(|| record([("valkey-cache", instance(&[("password", FIVE)], &[(6379, 49155)], &[]))]))]
#[case::a_share_with_no_structure(shop)]
#[case::a_share_with_no_secret(credentialless)]
fn each_form_of_empty_reads_back_as_written(#[case] value: fn() -> Result<Record, Refusal>) -> Result<(), Failure> {
    let value = value()?;
    assert_eq!(decoded(&serde_json::to_vec_pretty(&value)?)?, value, "decision 455: a record read back by the next command");
    Ok(())
}

#[rstest]
#[case::unknown_field_of_the_record(r#"{"instances":{},"extra":1}"#, "extra")]
#[case::unknown_field_of_an_instance(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{},"extra":1}}}"#, "instances.postgres.extra")]
#[case::unknown_field_of_a_share(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"secrets":{},"extra":1}}}}}"#, "instances.postgres.shares.portfolio.extra")]
#[case::repeated_instance(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{}},"postgres":{"secrets":{},"ports":{},"shares":{}}}}"#, "instances")]
#[case::repeated_secret(r#"{"instances":{"postgres":{"secrets":{"password":"one","password":"two"},"ports":{},"shares":{}}}}"#, "instances.postgres.secrets")]
#[case::repeated_port(r#"{"instances":{"postgres":{"secrets":{},"ports":{"5432":49153,"5432":49160},"shares":{}}}}"#, "instances.postgres.ports")]
#[case::repeated_share(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"secrets":{}},"portfolio":{"secrets":{}}}}}}"#, "instances.postgres.shares")]
#[case::repeated_secret_of_a_share(
    r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"secrets":{"portfolio":"one","portfolio":"two"}}}}}}"#,
    "instances.postgres.shares.portfolio.secrets"
)]
#[case::text_after_the_record(r#"{"instances":{}} {"instances":{}}"#, ".")]
fn a_field_the_engine_would_drop_on_its_next_write_is_refused_at_its_path(#[case] text: &str, #[case] path: &str) {
    // Decision 455's reason: a writer that kept one of two passwords, or none of a field it does not know, drops a password a part was made with.
    let decoded = &decoded(text.as_bytes());
    assert!(matches!(decoded, Err(error) if error.path().to_string() == path), "{text}\n  got:  {decoded:?}\n  want: refused at {path}");
}

#[rstest]
#[case::one_password(PASSWORD)]
#[case::an_admin_key_and_an_encryption_key(&[("access-key-id", Secret::Letters), ("secret-access-key", Secret::Letters), ("kek", Secret::Bytes)])]
fn an_instance_the_record_lacks_takes_a_secret_of_each_word_its_member_names_in_its_form(#[case] slots: &[(&str, Secret)]) -> Result<(), Failure> {
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: slots }];
    let after = drawn_of(&Record::default(), &wanted, &[])?;
    assert_eq!(after.instances.len(), 1, "the one wanted instance: {after:?}");
    assert_drawn(found(&after, "postgres")?, slots, "decision 286, from an empty record");
    Ok(())
}

#[test]
fn an_instance_the_record_holds_keeps_its_secrets_ports_and_shares_while_its_volume_holds_its_data() -> Result<(), Failure> {
    let held = full()?;
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD }];
    assert_eq!(drawn_of(&held, &wanted, &[&volume("postgres")])?, held, "decisions 286 and 360: nothing drawn again");
    Ok(())
}

#[test]
fn an_instance_held_and_one_lacked_keep_and_draw_in_one_command() -> Result<(), Failure> {
    let held = record([("postgres", instance(&[("password", ONE)], &[(5432, 49153)], &[]))])?;
    let wanted = [
        Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD },
        Part { instance: Name::try_new("valkey-cache")?, volume: &volume("valkey-cache"), secrets: PASSWORD },
    ];
    let after = drawn_of(&held, &wanted, &[&volume("postgres")])?;
    assert_eq!(after.instances.get(&Name::try_new("postgres")?), held.instances.get(&Name::try_new("postgres")?), "decision 286: the held instance as it was");
    assert_drawn(found(&after, "valkey-cache")?, PASSWORD, "decision 286, beside a held one");
    assert_eq!(after.instances.len(), 2, "the two wanted instances: {after:?}");
    Ok(())
}

#[test]
fn an_instance_no_command_wants_stays_in_the_record_with_its_volume() -> Result<(), Failure> {
    // Decision 456: a volume outlives its instance's request (decision 362), and a dropped password would refuse that instance once asked again.
    let held = unstarted()?;
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD }];
    assert_eq!(drawn_of(&held, &wanted, &[&volume("postgres"), &volume("seaweedfs")])?, held, "seaweedfs and valkey-cache kept unasked");
    Ok(())
}

#[test]
fn a_volume_of_another_backend_s_part_of_the_same_name_holds_no_password_of_this_one() -> Result<(), Failure> {
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD }];
    let after = drawn_of(&Record::default(), &wanted, &["zirbana.shop.local.postgres"])?;
    assert_drawn(found(&after, "postgres")?, PASSWORD, "decision 456 names this part's volume");
    Ok(())
}

#[rstest]
#[case::its_volume_observed(&["postgres"], &["postgres"], &["postgres"])]
#[case::two_volumes_observed(&["postgres", "valkey-cache"], &["postgres", "valkey-cache"], &["postgres", "valkey-cache"])]
#[case::beside_an_instance_drawn_anew(&["postgres", "valkey-cache"], &["postgres"], &["postgres"])]
fn a_record_lost_while_its_volume_holds_the_password_is_refused_naming_each_instance_and_volume(#[case] wanted: &[&str], #[case] volumes: &[&str], #[case] lost: &[&str]) -> Result<(), Refusal> {
    let kept = wanted.iter().map(|name| volume(name)).collect::<Vec<_>>();
    let parts = iter::zip(wanted, &kept).map(|(name, volume_name)| Ok(Part { instance: Name::try_new(*name)?, volume: volume_name, secrets: PASSWORD })).collect::<Result<Vec<_>, Refusal>>()?;
    let observed = volumes.iter().map(|name| volume(name)).collect::<BTreeSet<_>>();
    let want = lost.iter().map(|name| Ok(Lost { instance: Name::try_new(*name)?, volume: volume(name) })).collect::<Result<Vec<_>, Refusal>>()?;
    let got = drawn(&Record::default(), &parts, &observed, StdRng::seed_from_u64(456));
    assert_matches!(&got, Err(refused) if refused.len().get() == want.len() && want.iter().all(|refusal| refused.contains(refusal)), "decision 456, volumes {observed:?}, want {want:?}");
    Ok(())
}

#[test]
fn a_record_holding_other_instances_but_not_this_one_is_lost_alike() -> Result<(), Refusal> {
    let held = record([("seaweedfs", instance(&[("access-key-id", TWO), ("secret-access-key", THREE), ("kek", KEK)], &[(8333, 49156)], &[]))])?;
    let parts = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD }];
    let got = drawn(&held, &parts, &BTreeSet::from([volume("postgres"), volume("seaweedfs")]), StdRng::seed_from_u64(456));
    assert_eq!(got.map_err(Vec::from), Err(vec![Lost { instance: Name::try_new("postgres")?, volume: volume("postgres") }]), "decision 456, a record that lost one entry");
    Ok(())
}

#[test]
fn drawn_secrets_hold_digits_and_letters_of_both_cases() -> Result<(), Failure> {
    let names = (0..40).map(|index| format!("part{index}")).collect::<Vec<_>>();
    let volumes = names.iter().map(|name| volume(name)).collect::<Vec<_>>();
    let parts =
        iter::zip(&names, &volumes).map(|(name, volume_name)| Ok(Part { instance: Name::try_new(name.as_str())?, volume: volume_name, secrets: PASSWORD })).collect::<Result<Vec<_>, Refusal>>()?;
    let characters = drawn_of(&Record::default(), &parts, &[])?.instances.into_values().flat_map(|instance| instance.secrets.into_values()).collect::<String>();
    assert_eq!(characters.len(), 40 * 32, "decision 286: 32 characters for each of 40 instances");
    let classes = [u8::is_ascii_digit, u8::is_ascii_uppercase, u8::is_ascii_lowercase].map(|class| characters.bytes().any(|byte| class(&byte)));
    assert_eq!(classes, [true; 3], "decision 286, 1280 characters of 62: digits, upper case, and lower case each drawn: {characters}");
    Ok(())
}

#[test]
fn no_kept_port_before_a_first_start_leaves_nothing_to_replace() -> Result<(), Refusal> {
    let unstarted = unstarted()?;
    assert_eq!(replaced(&unstarted, &BTreeSet::from([49153])), (unstarted.clone(), BTreeSet::new()), "decision 360: Docker draws the first port");
    Ok(())
}

#[rstest]
#[case::every_kept_port_free(&[], &[(5432, 49153), (6432, 49154)], &[(6379, 49155)], &[])]
#[case::a_taken_port_no_part_kept(&[51000], &[(5432, 49153), (6432, 49154)], &[(6379, 49155)], &[])]
#[case::the_server_s(&[49153], &[(6432, 49154)], &[(6379, 49155)], &[("postgres", 5432, 49153)])]
#[case::the_pooler_s(&[49154], &[(5432, 49153)], &[(6379, 49155)], &[("postgres", 6432, 49154)])]
#[case::the_cache_s(&[49155], &[(5432, 49153), (6432, 49154)], &[], &[("valkey-cache", 6379, 49155)])]
#[case::two_at_once(&[49153, 49155, 51000], &[(6432, 49154)], &[], &[("postgres", 5432, 49153), ("valkey-cache", 6379, 49155)])]
fn a_kept_port_another_process_holds_leaves_the_record_and_is_named_replaced(
    #[case] taken: &[u16],
    #[case] postgres: &[(u16, u16)],
    #[case] cache: &[(u16, u16)],
    #[case] named: &[(&str, u16, u16)],
) -> Result<(), Refusal> {
    let want = named.iter().map(|(instance, port, was)| Ok(Replaced { instance: Name::try_new(*instance)?, port: *port, was: *was })).collect::<Result<BTreeSet<_>, Refusal>>()?;
    assert_eq!(
        replaced(&started(&[(5432, 49153), (6432, 49154)], &[(6379, 49155)])?, &taken.iter().copied().collect()),
        (started(postgres, cache)?, want),
        "decisions 332, 360, and 459: taken {taken:?}, every secret and share kept"
    );
    Ok(())
}

#[test]
fn the_hash_is_sha_256_over_the_form_and_each_file_by_name_and_bytes_in_name_order() {
    /// Decision 363's SHA-256 over `FORM`, `TABLES`, and `INDEX` in that order, each behind its length as eight big-endian bytes, by
    /// `shasum -a 256` over those bytes joined by hand, never from a run of `structure_hash`.
    const STRUCTURE_SHA256: &str = "b2fbe8edbddfe170493297c862d6734ee3bb799118d9e4736a74082cbac5017f";
    assert_eq!(structure_hash(FORM, [TABLES, INDEX]), STRUCTURE_SHA256, "decisions 363 and 462, each piece behind its length");
}

#[test]
fn the_hash_is_64_lowercase_hex_digits() {
    let hash = structure_hash(FORM, [TABLES, INDEX]);
    assert!(hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')), "ledger row 37, a SHA-256 as hex text: {hash}");
}

#[test]
fn files_given_in_another_order_hash_alike() {
    assert_eq!(structure_hash(FORM, [INDEX, TABLES]), structure_hash(FORM, [TABLES, INDEX]), "decision 363: files in name order, whatever order a folder lists them");
}

#[rstest]
#[case::another_form(br#"{"extensions":[],"structure":"db"}"#, &[TABLES, INDEX])]
#[case::a_file_renamed(FORM, &[TABLES, ("003-index.sql", INDEX.1)])]
#[case::a_byte_changed(FORM, &[TABLES, ("002-index.sql", b"CREATE INDEX note_id ON note (id) ;\n")])]
#[case::a_file_removed(FORM, &[TABLES])]
#[case::an_empty_file_added(FORM, &[TABLES, INDEX, ("003-empty.sql", b"")])]
#[case::bytes_moved_between_two_files(FORM, &[("001-tables.sql", b"CREATE TABLE note (id bigint PRIMARY KEY);\nCREATE".as_slice()), ("002-index.sql", b" INDEX note_id ON note (id);\n")])]
#[case::bytes_moved_from_a_name_into_its_file(FORM, &[("001-tables.sq", b"lCREATE TABLE note (id bigint PRIMARY KEY);\n".as_slice()), INDEX])]
fn any_change_of_the_form_or_the_folder_changes_the_hash(#[case] form: &[u8], #[case] files: &[(&str, &[u8])]) {
    // Decision 337 refuses a changed folder by this hash, so two folders that differ by a name or a byte never share one.
    assert_ne!(structure_hash(form, files.iter().copied()), structure_hash(FORM, [TABLES, INDEX]), "decision 363, against FORM, TABLES, and INDEX");
}

/// An instance's record of any secrets, ports, and shares, a credential holding any text a server may issue.
fn instances() -> impl Strategy<Value = Instance> {
    let share = (btree_map("[a-z_]{1,6}", any::<String>(), 0..3), option::of("[0-9a-f]{64}")).prop_map(|(secrets, structure)| Share { secrets, structure });
    (btree_map("[a-z-]{1,6}", any::<String>(), 0..3), btree_map(any::<u16>(), 1..=u16::MAX, 0..3), btree_map("[a-z0-9_]{1,6}", share, 0..3)).prop_map(|(secrets, ports, shares)| Instance {
        secrets,
        ports,
        shares,
    })
}

/// Instances keyed by names a test drew as text.
fn named(instances: BTreeMap<String, Instance>) -> Result<BTreeMap<Name, Instance>, Refusal> {
    instances.into_iter().map(|(name, instance)| Name::try_new(name.as_str()).map(|checked| (checked, instance))).collect()
}

proptest! {
    /// Every record reads back as the value written, whatever its names, ports, and credentials hold (decision 455).
    #[test]
    fn every_record_reads_back_as_written(instances in btree_map("[a-z]([a-z0-9-]{0,5}[a-z0-9])?", instances(), 0..4)) {
        let record = Record { instances: named(instances)? };
        prop_assert_eq!(decoded(&serde_json::to_vec_pretty(&record)?)?, record);
    }

    /// Under any record, wanted parts, and observed volumes, `drawn` refuses exactly each wanted instance the record lacks whose volume Docker
    /// holds, naming its volume, and otherwise keeps every held instance unchanged and gives each other wanted instance a secret of each word its
    /// member names alone, drawn in its form (decisions 286 and 456).
    #[test]
    fn drawn_keeps_what_is_held_draws_what_is_new_and_refuses_what_is_lost(
        held in btree_map("[a-d]", instances(), 0..4),
        wanted in btree_map("[a-d]", btree_map("[a-z]{1,3}", prop_oneof![Just(Secret::Letters), Just(Secret::Bytes)], 1..4), 0..4),
        observed in btree_set("[a-d]", 0..4),
        seed in any::<u64>(),
    ) {
        let record = Record { instances: named(held.clone())? };
        let kept = wanted.iter().map(|(name, slots)| (name, volume(name), slots.iter().map(|(word, form)| (word.as_str(), *form)).collect::<Vec<_>>())).collect::<Vec<_>>();
        let parts = kept.iter().map(|(name, volume_name, slots)| Ok(Part { instance: Name::try_new(name.as_str())?, volume: volume_name, secrets: slots })).collect::<Result<Vec<_>, Refusal>>()?;
        let volumes = observed.iter().map(|name| volume(name)).collect::<BTreeSet<_>>();
        let lost = wanted.keys().filter(|name| !held.contains_key(*name) && observed.contains(*name)).map(String::as_str).collect::<BTreeSet<_>>();
        match drawn(&record, &parts, &volumes, StdRng::seed_from_u64(seed)) {
            Err(refused) => {
                prop_assert_eq!(refused.iter().map(|refusal| refusal.instance.as_ref()).collect::<BTreeSet<&str>>(), lost.clone(), "each lost instance, once");
                prop_assert_eq!(refused.len().get(), lost.len(), "no instance named twice");
                for refusal in &refused {
                    prop_assert_eq!(&refusal.volume, &volume(refusal.instance.as_ref()), "each with its own volume");
                }
            }
            Ok(after) => {
                prop_assert!(lost.is_empty(), "lost {:?}, drawn {:?}", lost, after);
                for (name, instance) in &record.instances {
                    prop_assert_eq!(after.instances.get(name), Some(instance), "held `{}` unchanged", name.as_ref());
                }
                for (name, slots) in wanted.iter().filter(|(name, _)| !held.contains_key(*name)) {
                    let instance = after.instances.get(&Name::try_new(name.as_str())?);
                    prop_assert!(instance.is_some_and(|made| made.ports.is_empty() && made.shares.is_empty()), "new `{}`: {:?}", name, instance);
                    let secrets = instance.map(|made| &made.secrets);
                    let held_words = secrets.map(|held_secrets| held_secrets.keys().cloned().collect::<BTreeSet<_>>());
                    prop_assert_eq!(held_words, Some(slots.keys().cloned().collect()), "new `{}` holds each word its member names", name);
                    let formed = slots.iter().all(|(word, form)| secrets.and_then(|held_secrets| held_secrets.get(word)).is_some_and(|secret| follows(secret, *form)));
                    prop_assert!(formed, "new `{}`: {:?}", name, secrets);
                }
                let names = held.keys().chain(wanted.keys()).map(String::as_str).collect::<BTreeSet<_>>();
                prop_assert_eq!(after.instances.keys().map(AsRef::<str>::as_ref).collect::<BTreeSet<&str>>(), names, "held and wanted, no other");
            }
        }
    }
}
