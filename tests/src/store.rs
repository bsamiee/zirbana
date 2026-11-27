use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::{io, thread};

use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, btree_set};
use proptest::prelude::{Just, Strategy, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::subsequence;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::Value;
use serde_json::error::Category::{Data, Syntax};
use tokio::runtime::{Builder, Handle};
use zirbana_catalog::{Category, Member, machine, secrets};
use zirbana_store::{Instance, Lost, Part, Record, Replaced, Share, StoreError, drawn, files, ported, structure_hash, updated};
use zirbana_types::{Generated, Name, Refusal, read};

const FULL: &str = include_str!("../fixtures/store-full.json");

const UNSTARTED: &str = include_str!("../fixtures/store-unstarted.json");

const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

const THREE: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";

const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

const KEK: &str = "60d6688fb95be47cfd05eb23309d117443dcc3ae62535540e4a50876bd02eebd";

const PASSWORD: &[Generated] = &[Generated::Password];

const SEAWEEDFS: &[Generated] = &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];

const FORM: &[u8] = br#"{"extensions":["vector"],"structure":"db"}"#;

const TABLES: (&str, &[u8]) = ("001-tables.sql", b"CREATE TABLE note (id bigint PRIMARY KEY);\n");

const INDEX: (&str, &[u8]) = ("002-index.sql", b"CREATE INDEX note_id ON note (id);\n");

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
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn volume(instance: &str) -> String { format!("zirbana.tools.local.{instance}") }

fn instance(secrets: &[(Generated, &str)], ports: &[(u16, u16)], shares: &[(&str, Share)]) -> Instance {
    Instance {
        secrets: secrets.iter().map(|(secret, text)| (*secret, (*text).into())).collect(),
        ports: ports.iter().copied().collect(),
        shares: shares.iter().map(|(spelling, share)| ((*spelling).to_owned(), share.clone())).collect(),
    }
}

type Plain = (BTreeMap<Generated, String>, BTreeMap<u16, u16>, BTreeMap<String, BTreeMap<String, String>>);

fn plain(instance: &Instance) -> Plain {
    let shares = instance.shares.iter().map(|(spelling, share)| (spelling.clone(), share.secrets.iter().map(|(word, text)| (word.clone(), text.expose_secret().to_owned())).collect()));
    (instance.secrets.iter().map(|(secret, text)| (*secret, text.expose_secret().to_owned())).collect(), instance.ports.clone(), shares.collect())
}

fn plains(record: &Record) -> BTreeMap<String, Plain> { record.instances.iter().map(|(name, instance)| (name.to_string(), plain(instance))).collect() }

fn record<const N: usize>(instances: [(&str, Instance); N]) -> Result<Record, Refusal> {
    Ok(Record { instances: instances.into_iter().map(|(name, instance)| Name::try_new(name).map(|checked| (checked, instance))).collect::<Result<_, _>>()? })
}

fn portfolio() -> Share { Share { secrets: [("portfolio", TWO), ("portfolio_owner", THREE)].map(|(word, text)| (word.to_owned(), text.into())).into() } }

fn full() -> Result<Record, Refusal> { record([("postgres", instance(&[(Generated::Password, ONE)], &[(5432, 49153), (6432, 49154)], &[("portfolio", portfolio())]))]) }

fn unstarted() -> Result<Record, Refusal> {
    record([
        ("postgres", instance(&[(Generated::Password, ONE)], &[], &[])),
        ("seaweedfs", instance(&[(Generated::AccessKeyId, TWO), (Generated::SecretAccessKey, THREE), (Generated::KeyEncryptionKey, KEK)], &[], &[])),
        ("valkey-cache", instance(&[(Generated::Password, FIVE)], &[], &[])),
    ])
}

fn started(postgres: &[(u16, u16)], cache: &[(u16, u16)]) -> Result<Record, Refusal> {
    record([("postgres", instance(&[(Generated::Password, ONE)], postgres, &[("portfolio", portfolio())])), ("valkey-cache", instance(&[(Generated::Password, FIVE)], cache, &[]))])
}

fn drawn_of(held: &Record, wanted: &[Part<'_>], volumes: &[&str]) -> Result<Record, Failure> {
    drawn(held, wanted, &volumes.iter().map(|name| (*name).to_owned()).collect(), StdRng::seed_from_u64(286)).map_err(Failure::Lost)
}

fn found<'record>(record: &'record Record, name: &str) -> Result<&'record Instance, Failure> {
    let name = Name::try_new(name)?;
    record.instances.get(&name).ok_or(Failure::Missing(name))
}

fn follows(text: &str, secret: Generated) -> bool {
    match secret {
        Generated::KeyEncryptionKey => text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        Generated::Password | Generated::AccessKeyId | Generated::SecretAccessKey => text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_alphanumeric()),
    }
}

#[track_caller]
fn assert_drawn(instance: &Instance, slots: &[Generated], context: &str) {
    let texts = instance.secrets.iter().map(|(secret, text)| (*secret, text.expose_secret())).collect::<BTreeMap<_, _>>();
    assert_eq!(texts.keys().copied().collect::<Vec<_>>(), slots, "{context}: a secret of each word its member names, and no other");
    let unformed = texts.iter().filter(|(secret, text)| !follows(text, **secret)).collect::<Vec<_>>();
    assert!(unformed.is_empty(), "{context}: not drawn as decision 286 draws them: {unformed:?}");
    assert_eq!(texts.values().collect::<BTreeSet<_>>().len(), slots.len(), "{context}: each secret drawn apart: {texts:?}");
    assert!(instance.ports.is_empty() && instance.shares.is_empty(), "{context}: no port before a first start and no share: {:?}", plain(instance));
}

#[rstest]
#[case::user_scope("/Users/ann/.zirbana", "tools", "/Users/ann/.zirbana/store/tools.json", "/Users/ann/.zirbana/store/tools.lock")]
#[case::hyphenated_backend("/home/ann/.zirbana", "shop-api", "/home/ann/.zirbana/store/shop-api.json", "/home/ann/.zirbana/store/shop-api.lock")]
fn a_backend_s_record_and_its_lock_sit_in_store_of_the_engine_s_folder(#[case] folder: &str, #[case] backend: &str, #[case] file: &str, #[case] lock: &str) -> Result<(), Refusal> {
    assert_eq!(files(Path::new(folder), &Name::try_new(backend)?), [file, lock].map(PathBuf::from), "decision 455, under {folder}");
    Ok(())
}

#[test]
fn a_record_is_written_whole_by_rename_at_mode_0600_and_the_next_command_reads_it() -> Result<(), Failure> {
    let (runtime, folder, backend, next) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?, full()?);
    let [file, lock] = files(folder.path(), &backend);
    let missing = runtime.block_on(updated(folder.path(), &backend, |held| Ok(held.clone())))?;
    let written = runtime.block_on(updated(folder.path(), &backend, move |_| Ok(next)))?;
    let (bytes, before) = (fs_err::read(&file)?, fs_err::metadata(&file)?);
    let again = runtime.block_on(updated(folder.path(), &backend, |held| Ok(held.clone())))?;
    let listed = fs_err::read_dir(folder.path().join("store"))?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()?;
    let want = plains(&full()?);
    assert_eq!(
        [plains(&missing), plains(&written), plains(&read(&bytes)?), plains(&again)],
        [BTreeMap::new(), want.clone(), want.clone(), want],
        "decision 455: a missing file read as the empty record, then the record written returned, on the disk, and read by the next command"
    );
    assert_eq!(before.permissions().mode() & 0o777, 0o600, "decision 366");
    assert_ne!(before.ino(), fs_err::metadata(&file)?.ino(), "decision 455: written by rename, a new file in place of the old");
    assert_eq!(listed, BTreeSet::from([file, lock]), "the record and its lock alone, with no staged file left");
    Ok(())
}

#[test]
fn a_record_the_engine_cannot_read_is_refused_naming_its_file_and_is_left_as_it_was() -> Result<(), Failure> {
    const CUT: &[u8] = br#"{"instances":"#;
    let (runtime, folder, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let [file, _] = files(folder.path(), &backend);
    fs_err::create_dir_all(folder.path().join("store"))?;
    fs_err::write(&file, CUT)?;
    let refused = runtime.block_on(updated(folder.path(), &backend, |held| Ok(held.clone())));
    assert_matches!(&refused, Err(StoreError::Unread { file: named, source: _ }) if *named == file, "decision 455: a record the engine would drop on its next write");
    assert_eq!(fs_err::read(&file)?, CUT, "a refused record left as it was");
    Ok(())
}

#[test]
fn a_change_its_command_refuses_writes_no_record() -> Result<(), Failure> {
    let (runtime, folder, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let lost = nev![Lost { instance: Name::try_new("postgres")?, volume: volume("postgres") }];
    let refused = runtime.block_on(updated(folder.path(), &backend, move |_| Err(StoreError::Lost(lost))));
    let [file, _] = files(folder.path(), &backend);
    assert_matches!(refused, Err(StoreError::Lost(_)), "decision 456: the change's refusal is the command's");
    assert!(!fs_err::exists(&file)?, "decision 455: a refused change writes no record");
    Ok(())
}

#[test]
fn a_second_command_waits_on_the_lock_and_reads_what_the_first_wrote() -> Result<(), Failure> {
    const HELD: Duration = Duration::from_millis(500);
    let (runtime, folder, backend, next) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?, full()?);
    let (place, name, (handed, second)) = (folder.path().to_owned(), backend.clone(), mpsc::channel());
    runtime.block_on(updated(folder.path(), &backend, move |_| {
        let waiting = Handle::current().spawn(async move { updated(&place, &name, |held| Ok(held.clone())).await });
        thread::sleep(HELD);
        handed.send((waiting.is_finished(), waiting)).map_err(|mpsc::SendError(_)| io::Error::other("the case stopped reading"))?;
        Ok(next)
    }))?;
    let (ended, waiting) = second.try_recv().map_err(io::Error::other)?;
    let read = runtime.block_on(waiting).map_err(io::Error::from)??;
    assert_eq!((ended, plains(&read)), (false, plains(&full()?)), "decision 455: the second command still waited {HELD:?} into the first's hold, then read its record");
    Ok(())
}

#[rstest]
#[case::full(FULL, full)]
#[case::unstarted(UNSTARTED, unstarted)]
fn a_golden_record_reads_as_its_value(#[case] golden: &str, #[case] value: fn() -> Result<Record, Refusal>) -> Result<(), Failure> {
    assert_eq!(plains(&read(golden.as_bytes())?), plains(&value()?), "decision 455: each instance's passwords, keys, and ports, and each share's credential");
    Ok(())
}

#[test]
fn a_record_printed_is_alike_whatever_secrets_it_holds() -> Result<(), Failure> {
    const OTHER_KEK: &str = "807a17f4de925ee096f0dcfbb2b94429ec79743b42fec70dc183324506702650";
    let held = |[password, key, secret, role, migrator]: [&str; 5], kek: &str| {
        let share = Share { secrets: [("portfolio", role), ("portfolio_owner", migrator)].map(|(word, text)| (word.to_owned(), text.into())).into() };
        let seaweedfs = [(Generated::AccessKeyId, key), (Generated::SecretAccessKey, secret), (Generated::KeyEncryptionKey, kek)];
        record([("postgres", instance(&[(Generated::Password, password)], &[(5432, 49153)], &[("portfolio", share)])), ("seaweedfs", instance(&seaweedfs, &[(8333, 49156)], &[]))])
    };
    let printed = |texts, kek| held(texts, kek).map(|record| format!("{record:?}"));
    assert_eq!(printed([ONE, TWO, THREE, FIVE, ONE], KEK)?, printed([TWO, THREE, FIVE, ONE, TWO], OTHER_KEK)?, "every secret of an instance and of a share apart");
    Ok(())
}

#[test]
fn the_full_record_is_written_as_the_full_golden_record() -> Result<(), Failure> {
    assert_eq!(serde_json::to_value(full()?)?, serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(FULL))?, "decision 455, compared as JSON");
    Ok(())
}

#[rstest]
#[case::unknown_field_of_the_record(r#"{"instances":{},"extra":1}"#, "extra", Data)]
#[case::unknown_field_of_an_instance(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{},"extra":1}}}"#, "instances.postgres.extra", Data)]
#[case::unknown_field_of_a_share(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"secrets":{},"extra":1}}}}}"#, "instances.postgres.shares.portfolio.extra", Data)]
#[case::repeated_instance(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{}},"postgres":{"secrets":{},"ports":{},"shares":{}}}}"#, "instances", Data)]
#[case::repeated_secret(r#"{"instances":{"postgres":{"secrets":{"password":"one","password":"two"},"ports":{},"shares":{}}}}"#, "instances.postgres.secrets", Data)]
#[case::repeated_port(r#"{"instances":{"postgres":{"secrets":{},"ports":{"5432":49153,"5432":49160},"shares":{}}}}"#, "instances.postgres.ports", Data)]
#[case::repeated_share(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"secrets":{}},"portfolio":{"secrets":{}}}}}}"#, "instances.postgres.shares", Data)]
#[case::repeated_secret_of_a_share(
    r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"secrets":{"portfolio":"one","portfolio":"two"}}}}}}"#,
    "instances.postgres.shares.portfolio.secrets",
    Data
)]
#[case::a_secret_no_member_reads(r#"{"instances":{"postgres":{"secrets":{"token":"one"},"ports":{},"shares":{}}}}"#, "instances.postgres.secrets.?", Data)]
#[case::text_after_the_record(r#"{"instances":{}} {"instances":{}}"#, ".", Syntax)]
#[case::a_list_for_the_record("[{}]", ".", Data)]
#[case::a_list_for_an_instance(r#"{"instances":{"postgres":[{},{},{}]}}"#, "instances.postgres", Data)]
#[case::a_list_for_a_share(r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":[{},null]}}}}"#, "instances.postgres.shares.portfolio", Data)]
fn a_field_the_engine_would_drop_on_its_next_write_is_refused_at_its_path(#[case] text: &str, #[case] path: &str, #[case] kind: serde_json::error::Category) {
    let decoded = &read::<Record>(text.as_bytes());
    assert!(matches!(decoded, Err(error) if error.path().to_string() == path && error.inner().classify() == kind), "{text}\n  got:  {decoded:?}\n  want: refused at {path} as {kind:?}");
}

#[rstest]
#[case::one_password(PASSWORD)]
#[case::an_admin_key_and_an_encryption_key(SEAWEEDFS)]
fn an_instance_the_record_lacks_takes_a_secret_of_each_word_its_member_names_in_its_form(#[case] slots: &[Generated]) -> Result<(), Failure> {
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
    assert_eq!(plains(&drawn_of(&held, &wanted, &[&volume("postgres")])?), plains(&held), "decisions 286 and 360: nothing drawn again");
    Ok(())
}

#[test]
fn an_instance_held_and_one_lacked_keep_and_draw_in_one_command() -> Result<(), Failure> {
    let held = record([("postgres", instance(&[(Generated::Password, ONE)], &[(5432, 49153)], &[]))])?;
    let wanted = [
        Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD },
        Part { instance: Name::try_new("valkey-cache")?, volume: &volume("valkey-cache"), secrets: PASSWORD },
    ];
    let after = drawn_of(&held, &wanted, &[&volume("postgres")])?;
    assert_eq!(plain(found(&after, "postgres")?), plain(found(&held, "postgres")?), "decision 286: the held instance as it was");
    assert_drawn(found(&after, "valkey-cache")?, PASSWORD, "decision 286, beside a held one");
    assert_eq!(after.instances.len(), 2, "the two wanted instances: {after:?}");
    Ok(())
}

#[test]
fn an_instance_no_command_wants_stays_in_the_record_with_its_volume() -> Result<(), Failure> {
    let held = unstarted()?;
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD }];
    assert_eq!(plains(&drawn_of(&held, &wanted, &[&volume("postgres"), &volume("seaweedfs")])?), plains(&held), "seaweedfs and valkey-cache kept unasked");
    Ok(())
}

#[test]
fn a_held_instance_takes_each_secret_its_part_now_reads_and_keeps_every_other() -> Result<(), Failure> {
    let held = record([("seaweedfs", instance(&[(Generated::AccessKeyId, TWO), (Generated::SecretAccessKey, THREE)], &[(8333, 49156)], &[]))])?;
    let wanted = [Part { instance: Name::try_new("seaweedfs")?, volume: &volume("seaweedfs"), secrets: SEAWEEDFS }];
    let (mut texts, ports, _) = plain(found(&drawn_of(&held, &wanted, &[])?, "seaweedfs")?);
    let drawn = texts.remove(&Generated::KeyEncryptionKey);
    assert_eq!(
        (texts, ports),
        (BTreeMap::from([(Generated::AccessKeyId, TWO.to_owned()), (Generated::SecretAccessKey, THREE.to_owned())]), BTreeMap::from([(8333, 49156)])),
        "the two held, unchanged"
    );
    assert!(drawn.as_deref().is_some_and(|text| follows(text, Generated::KeyEncryptionKey)), "decision 286, the lacked one drawn: {drawn:?}");
    Ok(())
}

#[test]
fn a_held_instance_lacking_a_secret_while_its_volume_holds_data_is_lost() -> Result<(), Refusal> {
    let held = record([("seaweedfs", instance(&[(Generated::AccessKeyId, TWO), (Generated::SecretAccessKey, THREE)], &[(8333, 49156)], &[]))])?;
    let parts = [Part { instance: Name::try_new("seaweedfs")?, volume: &volume("seaweedfs"), secrets: SEAWEEDFS }];
    let got = drawn(&held, &parts, &BTreeSet::from([volume("seaweedfs")]), StdRng::seed_from_u64(456));
    assert_eq!(got.map(|_| ()).map_err(Vec::from), Err(vec![Lost { instance: Name::try_new("seaweedfs")?, volume: volume("seaweedfs") }]), "decision 456");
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
    let (mut random, mut control) = (StdRng::seed_from_u64(456), StdRng::seed_from_u64(456));
    let got = drawn(&Record::default(), &parts, &observed, &mut random);
    assert_matches!(&got, Err(refused) if refused.len().get() == want.len() && want.iter().all(|refusal| refused.contains(refusal)), "decision 456, volumes {observed:?}, want {want:?}");
    assert_eq!(random.random::<u64>(), control.random::<u64>(), "decision 456: nothing drawn from the random source");
    Ok(())
}

#[test]
fn a_lost_secret_is_told_naming_each_instance_and_its_volume() -> Result<(), Refusal> {
    let lost = nev![Lost { instance: Name::try_new("postgres")?, volume: "data-one".to_owned() }, Lost { instance: Name::try_new("seaweedfs")?, volume: "data-two".to_owned() }];
    let told = StoreError::Lost(lost).to_string();
    let want = "the store lacks a secret `postgres` reads, and its volume `data-one` may hold data written under it
the store lacks a secret `seaweedfs` reads, and its volume `data-two` may hold data written under it
";
    assert_eq!(told, want, "decision 456");
    Ok(())
}

#[test]
fn a_record_holding_other_instances_but_not_this_one_is_lost_alike() -> Result<(), Refusal> {
    let held = record([("seaweedfs", instance(&[(Generated::AccessKeyId, TWO), (Generated::SecretAccessKey, THREE), (Generated::KeyEncryptionKey, KEK)], &[(8333, 49156)], &[]))])?;
    let parts = [Part { instance: Name::try_new("postgres")?, volume: &volume("postgres"), secrets: PASSWORD }];
    let got = drawn(&held, &parts, &BTreeSet::from([volume("postgres"), volume("seaweedfs")]), StdRng::seed_from_u64(456));
    assert_eq!(got.map(|_| ()).map_err(Vec::from), Err(vec![Lost { instance: Name::try_new("postgres")?, volume: volume("postgres") }]), "decision 456, a record that lost one entry");
    Ok(())
}

#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres)]
#[case::cache(Category::Cache, Member::Valkey)]
#[case::key_value(Category::KeyValue, Member::Valkey)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs)]
fn what_the_store_draws_for_a_part_is_what_its_containers_read(#[case] category: Category, #[case] member: Member) -> Result<(), Failure> {
    let name = Name::try_new("main")?;
    let wanted = [Part { instance: name.clone(), volume: &volume("main"), secrets: secrets(category, member).unwrap_or_default() }];
    let kept = drawn_of(&Record::default(), &wanted, &[])?;
    let formed = machine(category, member, &name, &found(&kept, "main")?.secrets);
    assert!(formed.is_some(), "{category:?} of {member:?} under {:?}", wanted[0].secrets);
    Ok(())
}

#[test]
fn drawn_secrets_hold_digits_and_letters_of_both_cases() -> Result<(), Failure> {
    let names = (0..40).map(|index| format!("part{index}")).collect::<Vec<_>>();
    let volumes = names.iter().map(|name| volume(name)).collect::<Vec<_>>();
    let parts =
        iter::zip(&names, &volumes).map(|(name, volume_name)| Ok(Part { instance: Name::try_new(name.as_str())?, volume: volume_name, secrets: PASSWORD })).collect::<Result<Vec<_>, Refusal>>()?;
    let drawn = drawn_of(&Record::default(), &parts, &[])?;
    let characters = drawn.instances.values().flat_map(|instance| instance.secrets.values().map(ExposeSecret::expose_secret)).collect::<String>();
    assert_eq!(characters.len(), 40 * 32, "decision 286: 32 characters for each of 40 instances");
    let classes = [u8::is_ascii_digit, u8::is_ascii_uppercase, u8::is_ascii_lowercase].map(|class| characters.bytes().any(|byte| class(&byte)));
    assert_eq!(classes, [true; 3], "decision 286, 1280 characters of 62: digits, upper case, and lower case each drawn: {characters}");
    Ok(())
}

fn free(port: u16) -> bool { [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].into_iter().all(|address| TcpListener::bind((address, port)).is_ok()) }

fn unheld() -> io::Result<u16> {
    loop {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        if free(port) {
            return Ok(port);
        }
    }
}

#[test]
fn each_wanted_port_with_none_kept_is_drawn_free_and_apart() -> Result<(), Failure> {
    let unstarted = unstarted()?;
    let (postgres, cache) = (Name::try_new("postgres")?, Name::try_new("valkey-cache")?);
    let wanted = [(&postgres, 5432), (&postgres, 6432), (&cache, 6379)];
    let (kept, named) = ported(&unstarted, wanted, &BTreeSet::new())?;
    let drawn = wanted.map(|(instance, port)| kept.instances.get(instance).and_then(|held| held.ports.get(&port)).copied()).into_iter().collect::<Option<BTreeSet<_>>>();
    assert_eq!(drawn.as_ref().map(|ports| (ports.len(), ports.iter().all(|port| free(*port)))), Some((3, true)), "ports drawn: {drawn:?}");
    let unported = |record: &Record| plains(record).into_iter().map(|(name, (secrets, _, shares))| (name, secrets, shares)).collect::<Vec<_>>();
    assert_eq!((unported(&kept), named), (unported(&unstarted), BTreeSet::new()), "every secret kept, `seaweedfs` untouched, and nothing replaced");
    Ok(())
}

#[rstest]
#[case::free(None, false, true, false)]
#[case::taken_by_another_process(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), false, true, true)]
#[case::taken_on_the_ipv6_loopback(Some(IpAddr::V6(Ipv6Addr::LOCALHOST)), false, true, true)]
#[case::taken_on_both_families_at_once(Some(IpAddr::V6(Ipv6Addr::UNSPECIFIED)), false, true, true)]
#[case::taken_by_a_container_of_the_project(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), true, true, false)]
#[case::taken_and_of_an_instance_no_command_wants(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), false, false, false)]
fn a_kept_port_stays_unless_another_process_holds_it_and_its_instance_is_wanted(
    #[case] holder: Option<IpAddr>,
    #[case] published: bool,
    #[case] wanted: bool,
    #[case] replaced: bool,
) -> Result<(), Failure> {
    let was = unheld()?;
    let held = holder.map(|address| TcpListener::bind((address, was))).transpose()?;
    let (postgres, cache) = (Name::try_new("postgres")?, Name::try_new("valkey-cache")?);
    let wanted = if wanted { (&postgres, 5432) } else { (&cache, 6379) };
    let (kept, named) = ported(&started(&[(5432, was)], &[])?, [wanted], &published.then_some(was).into_iter().collect())?;
    drop(held);
    let now = kept.instances.get(&postgres).and_then(|instance| instance.ports.get(&5432)).copied().ok_or_else(|| Failure::Missing(postgres.clone()))?;
    let want = replaced.then(|| Replaced { instance: postgres.clone(), port: 5432, was }).into_iter().collect::<BTreeSet<_>>();
    assert_eq!((now == was, named), (!replaced, want), "kept {was}, held by {holder:?}, published {published}");
    assert!(now == was || free(now), "the port drawn in place of {was}, {now}, is free");
    Ok(())
}

#[rstest]
#[case::drawn(false)]
#[case::kept(true)]
fn a_container_port_named_twice_takes_one_port_and_replaces_none(#[case] kept: bool) -> Result<(), Failure> {
    let postgres = Name::try_new("postgres")?;
    let held = started(&kept.then(unheld).transpose()?.map(|was| (5432, was)).into_iter().collect::<Vec<_>>(), &[])?;
    let (after, named) = ported(&held, [(&postgres, 5432), (&postgres, 5432)], &BTreeSet::new())?;
    let ports = after.instances.get(&postgres).map(|instance| instance.ports.len());
    assert_eq!((ports, named), (Some(1), BTreeSet::new()), "5432 named twice, a port kept: {kept}");
    Ok(())
}

#[test]
fn the_hash_is_sha_256_over_the_form_and_each_file_by_name_and_bytes_in_name_order() {
    const STRUCTURE_SHA256: &str = "b2fbe8edbddfe170493297c862d6734ee3bb799118d9e4736a74082cbac5017f";
    assert_eq!(structure_hash(FORM, [TABLES, INDEX]), STRUCTURE_SHA256, "decision 363, each piece behind its length");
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
#[case::bytes_moved_from_a_name_into_its_file(FORM, &[("001-tables.sq", b"lCREATE TABLE note (id bigint PRIMARY KEY);\n".as_slice()), INDEX])]
fn any_change_of_the_form_or_the_folder_changes_the_hash(#[case] form: &[u8], #[case] files: &[(&str, &[u8])]) {
    assert_ne!(structure_hash(form, files.iter().copied()), structure_hash(FORM, [TABLES, INDEX]), "decision 363, against FORM, TABLES, and INDEX");
}

const SECRETS: [Generated; 4] = [Generated::Password, Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];

fn instances() -> impl Strategy<Value = Instance> {
    let share = btree_map("[a-z_]{1,6}", any::<String>(), 0..3).prop_map(|secrets| Share { secrets: secrets.into_iter().map(|(word, text)| (word, text.into())).collect() });
    let generated = prop_oneof![Just(SECRETS[0]), Just(SECRETS[1]), Just(SECRETS[2]), Just(SECRETS[3])];
    (btree_map(generated, any::<String>(), 0..3), btree_map(any::<u16>(), 1..=u16::MAX, 0..3), btree_map("[a-z0-9_]{1,6}", share, 0..3)).prop_map(|(secrets, ports, shares)| Instance {
        secrets: secrets.into_iter().map(|(secret, text)| (secret, text.into())).collect(),
        ports,
        shares,
    })
}

fn named(instances: BTreeMap<String, Instance>) -> Result<BTreeMap<Name, Instance>, Refusal> {
    instances.into_iter().map(|(name, instance)| Name::try_new(name.as_str()).map(|checked| (checked, instance))).collect()
}

proptest! {
    #[test]
    fn every_record_reads_back_as_written(instances in btree_map("[a-z](-?[a-z0-9]){0,6}", instances(), 0..4)) {
        let record = Record { instances: named(instances)? };
        prop_assert_eq!(plains(&read(&serde_json::to_vec_pretty(&record)?)?), plains(&record));
    }

    #[test]
    fn drawn_keeps_what_is_held_draws_what_is_lacked_and_refuses_what_is_lost(
        held in btree_map("[a-d]", instances(), 0..4),
        wanted in btree_map("[a-d]", subsequence(SECRETS.to_vec(), 0..=4), 0..4),
        observed in btree_set("[a-d]", 0..4),
        seed in any::<u64>(),
    ) {
        let record = Record { instances: named(held.clone())? };
        let rows = wanted.iter().map(|(name, slots)| (name, volume(name), slots)).collect::<Vec<_>>();
        let parts = rows.iter().map(|(name, volume_name, slots)| Ok(Part { instance: Name::try_new(name.as_str())?, volume: volume_name, secrets: slots })).collect::<Result<Vec<_>, Refusal>>()?;
        let volumes = observed.iter().map(|name| volume(name)).collect::<BTreeSet<_>>();
        let lacked = |name: &String, slots: &[Generated]| slots.iter().copied().filter(|secret| held.get(name).is_none_or(|instance| !instance.secrets.contains_key(secret))).collect::<BTreeSet<_>>();
        let lost = wanted.iter().filter(|(name, slots)| !lacked(name, slots).is_empty() && observed.contains(*name)).map(|(name, _)| name.as_str()).collect::<BTreeSet<_>>();
        match drawn(&record, &parts, &volumes, StdRng::seed_from_u64(seed)) {
            Err(refused) => {
                prop_assert_eq!(refused.iter().map(|refusal| refusal.instance.as_ref()).collect::<BTreeSet<&str>>(), lost.clone(), "each lost instance, once");
                prop_assert_eq!(refused.len().get(), lost.len(), "no instance named twice");
                for refusal in &refused {
                    prop_assert_eq!(&refusal.volume, &volume(refusal.instance.as_ref()), "each with its own volume");
                }
            }
            Ok(after) => {
                prop_assert!(lost.is_empty(), "lost {:?}", lost);
                for (name, instance) in held.iter().filter(|(name, _)| !wanted.contains_key(*name)) {
                    prop_assert_eq!(after.instances.get(&Name::try_new(name.as_str())?).map(plain), Some(plain(instance)), "unwanted `{}` unchanged", name);
                }
                for (name, slots) in &wanted {
                    let before = held.get(name).cloned().unwrap_or_default();
                    let made = after.instances.get(&Name::try_new(name.as_str())?).cloned().unwrap_or_default();
                    let ((secrets, ports, shares), (held_secrets, held_ports, held_shares)) = (plain(&made), plain(&before));
                    let (kept, drawn) = secrets.into_iter().partition::<BTreeMap<_, _>, _>(|(secret, _)| held_secrets.contains_key(secret));
                    prop_assert_eq!(drawn.keys().copied().collect::<BTreeSet<_>>(), lacked(name, slots), "`{}` draws each secret it lacked alone", name);
                    prop_assert!(drawn.iter().all(|(secret, text)| follows(text, *secret)), "`{}` draws each in its form: {:?}", name, drawn);
                    prop_assert_eq!((kept, ports, shares), (held_secrets, held_ports, held_shares), "`{}` keeps each secret it held, its ports, and its shares", name);
                }
                let names = held.keys().chain(wanted.keys()).map(String::as_str).collect::<BTreeSet<_>>();
                prop_assert_eq!(after.instances.keys().map(AsRef::<str>::as_ref).collect::<BTreeSet<&str>>(), names, "held and wanted, no other");
            }
        }
    }
}
