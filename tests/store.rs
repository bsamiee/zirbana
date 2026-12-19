mod bucket;
mod files;

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::{NonZero, TryFromIntError};
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;

use nonempty_collections::NEVec;
use proptest::collection::{btree_map, btree_set};
use proptest::prelude::{Just, Strategy, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::{select, subsequence};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use zirbana_document::{Generated, Name, Refusal, read};
use zirbana_state::{CredentialKind, CredentialRequest, Instance, Lost, Record, Replaced, ShareCredentials, assign_ports, draw_credentials, draw_secrets};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

const THREE: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";

const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

const SECRETS: [Generated; 4] = [Generated::Password, Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Zero(#[from] TryFromIntError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("refused as lost: {0:?}")]
    Lost(NEVec<Lost>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn volume(instance: &str) -> String { format!("zirbana.tools.local.{instance}") }

fn instance(secrets: &[(Generated, &str)], ports: &[(u16, u16)], shares: Vec<(&str, ShareCredentials)>) -> Result<Instance, TryFromIntError> {
    let ports = ports.iter().map(|&(container, loopback)| Ok((NonZero::try_from(container)?, NonZero::try_from(loopback)?))).collect::<Result<_, TryFromIntError>>()?;
    let shares = shares.into_iter().map(|(spelling, share)| (spelling.to_owned(), share)).collect();
    Ok(Instance { secrets: secrets.iter().map(|&(secret, text)| (secret, text.into())).collect(), ports, shares, ..Instance::default() })
}

fn record<const N: usize>(instances: [(&str, Instance); N]) -> Result<Record, Refusal> {
    Ok(Record { instances: instances.into_iter().map(|(name, instance)| Ok((Name::try_new(name)?, instance))).collect::<Result<_, Refusal>>()? })
}

fn named(instances: BTreeMap<String, Instance>) -> Result<BTreeMap<Name, Instance>, Refusal> { instances.into_iter().map(|(name, instance)| Ok((Name::try_new(name)?, instance))).collect() }

fn exposed(share: &ShareCredentials) -> (CredentialKind, Vec<String>) {
    let (holds, texts) = match share {
        ShareCredentials::Login { password } => (CredentialKind::Login, vec![password]),
        ShareCredentials::Migrated { password, migrator } => (CredentialKind::Migrated, vec![password, migrator]),
        ShareCredentials::Key { id, secret } => (CredentialKind::Key, vec![id, secret]),
    };
    (holds, texts.into_iter().map(|text| text.expose_secret().to_owned()).collect())
}

fn plain(instance: &Instance) -> (BTreeMap<Generated, String>, BTreeMap<NonZero<u16>, NonZero<u16>>, BTreeMap<String, (CredentialKind, Vec<String>)>) {
    let texts = instance.secrets.iter().map(|(&secret, text)| (secret, text.expose_secret().to_owned())).collect();
    (texts, instance.ports.clone(), instance.shares.iter().map(|(spelling, share)| (spelling.clone(), exposed(share))).collect())
}

fn plains(record: &Record) -> BTreeMap<String, (BTreeMap<Generated, String>, BTreeMap<NonZero<u16>, NonZero<u16>>, BTreeMap<String, (CredentialKind, Vec<String>)>)> {
    record.instances.iter().map(|(name, instance)| (name.to_string(), plain(instance))).collect()
}

// --- [FORMS]

fn alphabet(secret: Generated) -> (usize, fn(&char) -> bool, usize) {
    match secret {
        Generated::Password | Generated::SecretAccessKey => (32, char::is_ascii_alphanumeric, 62),
        Generated::AccessKeyId => (32, |character| character.is_ascii_digit() || character.is_ascii_uppercase(), 36),
        Generated::KeyEncryptionKey => (64, |character| matches!(character, '0'..='9' | 'a'..='f'), 16),
    }
}

fn formed(secret: Generated, text: &str) -> bool {
    let (length, class, _) = alphabet(secret);
    text.len() == length && text.chars().all(|character| class(&character))
}

// --- [READ]

#[test]
fn share_reads_a_login_a_migrated_database_and_a_key_each_under_its_own_tag() -> Result<(), Failure> {
    let text = concat!(
        r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"#,
        r#""blog":{"login":{"password":"q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP"}},"#,
        r#""shop":{"migrated":{"password":"Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf","migrator":"e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU"}}}},"#,
        r#""seaweedfs":{"secrets":{},"ports":{},"shares":{"#,
        r#""files":{"key":{"id":"Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf","secret":"m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA"}}}}}}"#,
    );
    let record = read::<Record>(text.as_bytes())?;
    let shares = record.instances.values().flat_map(|held| held.shares.iter().map(|(spelling, share)| (spelling.as_str(), exposed(share)))).collect::<BTreeMap<_, _>>();
    let want = BTreeMap::from([
        ("blog", (CredentialKind::Login, vec![ONE.to_owned()])),
        ("files", (CredentialKind::Key, vec![TWO.to_owned(), FIVE.to_owned()])),
        ("shop", (CredentialKind::Migrated, vec![TWO.to_owned(), THREE.to_owned()])),
    ]);
    assert_eq!(shares, want, "a login's password, a migrated share's runtime and migrator passwords, and a key's id and secret");
    Ok(())
}

#[rstest]
#[case::repeated_port(r#"{"instances":{"postgres":{"secrets":{},"ports":{"5432":49153,"5432":49160},"shares":{}}}}"#, "instances.postgres.ports")]
#[case::container_port_zero(r#"{"instances":{"postgres":{"secrets":{},"ports":{"0":49153},"shares":{}}}}"#, "instances.postgres.ports.0")]
#[case::loopback_port_zero(r#"{"instances":{"postgres":{"secrets":{},"ports":{"5432":0},"shares":{}}}}"#, "instances.postgres.ports.5432")]
#[case::a_secret_no_member_reads(r#"{"instances":{"postgres":{"secrets":{"token":"one"},"ports":{},"shares":{}}}}"#, "instances.postgres.secrets.?")]
#[case::repeated_share(
    r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"login":{"password":"one"}},"portfolio":{"login":{"password":"two"}}}}}}"#,
    "instances.postgres.shares"
)]
#[case::unknown_field_of_a_share(
    r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"login":{"password":"one","extra":1}}}}}}"#,
    "instances.postgres.shares.portfolio.login.extra"
)]
#[case::a_migrated_share_without_its_migrator(
    r#"{"instances":{"postgres":{"secrets":{},"ports":{},"shares":{"portfolio":{"migrated":{"password":"one"}}}}}}"#,
    "instances.postgres.shares.portfolio.migrated"
)]
#[case::a_key_id_without_its_secret(r#"{"instances":{"seaweedfs":{"secrets":{},"ports":{},"shares":{"files":{"key":{"id":"one"}}}}}}"#, "instances.seaweedfs.shares.files.key")]
fn a_record_the_engine_would_misread_is_refused_at_its_path(#[case] text: &str, #[case] path: &str) {
    let decoded = read::<Record>(text.as_bytes());
    assert_matches!(&decoded, Err(refused) if refused.path().to_string() == path, "{text}\n  want: refused at {path}");
}

// --- [DRAWN]

#[rstest]
#[case::password(Generated::Password)]
#[case::access_key_id(Generated::AccessKeyId)]
#[case::secret_access_key(Generated::SecretAccessKey)]
#[case::key_encryption_key(Generated::KeyEncryptionKey)]
fn each_drawn_secret_takes_its_word_s_length_and_whole_alphabet_and_no_other_character(#[case] word: Generated) -> Result<(), Failure> {
    let names = (0..40).map(|index| Name::try_new(format!("part{index}"))).collect::<Result<Vec<_>, _>>()?;
    let parts = names.iter().map(|name| CredentialRequest { instance: name.clone(), volume: None, secrets: slice::from_ref(&word) }).collect::<Vec<_>>();
    let after = draw_secrets(Record::default(), &parts, &BTreeSet::new(), StdRng::seed_from_u64(286)).map_err(Failure::Lost)?;
    let texts = after.instances.values().flat_map(|held| held.secrets.values().map(|text| text.expose_secret().to_owned())).collect::<Vec<_>>();
    let (length, class, size) = alphabet(word);
    let (distinct, lengths) = (texts.iter().collect::<BTreeSet<_>>().len(), texts.iter().map(String::len).collect::<BTreeSet<_>>());
    let characters = texts.iter().flat_map(|text| text.chars()).collect::<BTreeSet<_>>();
    assert_eq!((distinct, lengths, characters.len()), (40, BTreeSet::from([length]), size), "{word}: 40 secrets apart, each {length} long, every character of its alphabet drawn: {characters:?}");
    assert!(characters.iter().all(class), "{word}: no character outside its alphabet: {characters:?}");
    Ok(())
}

#[test]
fn drawn_reads_nothing_from_its_random_source_where_it_draws_nothing() -> Result<(), Failure> {
    let held =
        record([("postgres", instance(&[(Generated::Password, ONE)], &[], vec![])?), ("seaweedfs", instance(&[(Generated::AccessKeyId, TWO), (Generated::SecretAccessKey, THREE)], &[], vec![])?)])?;
    let cases: [(&str, &[(&str, &[Generated])], &[&str], Result<(), &[&str]>); _] = [
        ("every secret held", &[("postgres", &[Generated::Password]), ("seaweedfs", &[Generated::AccessKeyId, Generated::SecretAccessKey])], &["postgres", "seaweedfs"], Ok(())),
        (
            "a secret lost beside one lacked",
            &[("valkey-cache", &[Generated::Password]), ("seaweedfs", &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey])],
            &["seaweedfs"],
            Err(&["seaweedfs"]),
        ),
    ];
    cases.into_iter().try_for_each(|(case, wanted, observed, want)| {
        let volumes = wanted.iter().map(|(name, _)| volume(name)).collect::<Vec<_>>();
        let parts = iter::zip(wanted, &volumes)
            .map(|(&(name, secrets), kept)| Ok(CredentialRequest { instance: Name::try_new(name)?, volume: Some(kept.as_str()), secrets }))
            .collect::<Result<Vec<_>, Refusal>>()?;
        let observed = observed.iter().map(|name| volume(name)).collect::<BTreeSet<_>>();
        let (mut random, mut control) = (StdRng::seed_from_u64(286), StdRng::seed_from_u64(286));
        let got = draw_secrets(held.clone(), &parts, &observed, &mut random)
            .map(|after| plains(&after))
            .map_err(|refused| refused.into_iter().map(|Lost { instance, volume: observed_volume }| (instance.to_string(), observed_volume)).collect::<Vec<_>>());
        let want = want.map(|()| plains(&held)).map_err(|lost| lost.iter().map(|&name| (name.to_owned(), volume(name))).collect::<Vec<_>>());
        assert_eq!(got, want, "{case}: the record as it was, or each instance lost with its volume");
        assert_eq!(random.random::<u64>(), control.random::<u64>(), "{case}: nothing drawn from the random source");
        Ok(())
    })
}

// --- [SHARED]

#[test]
fn a_share_keeps_each_secret_it_holds_and_draws_each_secret_its_ask_lacks() -> Result<(), Failure> {
    let (postgres, cache) = (Name::try_new("postgres")?, Name::try_new("valkey-cache")?);
    let held = record([
        (
            "postgres",
            instance(
                &[(Generated::Password, ONE)],
                &[],
                vec![
                    ("blog", ShareCredentials::Login { password: FIVE.into() }),
                    ("portfolio", ShareCredentials::Login { password: TWO.into() }),
                    ("shop", ShareCredentials::Migrated { password: THREE.into(), migrator: ONE.into() }),
                ],
            )?,
        ),
        ("valkey-cache", instance(&[(Generated::Password, FIVE)], &[], vec![("portfolio_cache", ShareCredentials::Login { password: ONE.into() })])?),
    ])?;
    let asked = [("portfolio", CredentialKind::Migrated), ("shop", CredentialKind::Login), ("shop_owner", CredentialKind::Login), ("notes", CredentialKind::Migrated), ("files", CredentialKind::Key)];
    let after = draw_credentials(held.clone(), &postgres, asked, StdRng::seed_from_u64(286));
    let shares = after.instances.get(&postgres).map_or_default(|kept| kept.shares.iter().map(|(spelling, share)| (spelling.as_str(), exposed(share))).collect::<BTreeMap<_, _>>());
    let got = |spelling: &str| shares.get(spelling).map(|(holds, texts)| (*holds, texts.as_slice()));
    assert_eq!(shares.keys().copied().collect::<Vec<_>>(), ["blog", "files", "notes", "portfolio", "shop", "shop_owner"], "each share held or asked, no other");
    assert_eq!(got("blog"), Some((CredentialKind::Login, [FIVE.to_owned()].as_slice())), "a share no ask names kept");
    assert_eq!(got("shop"), Some((CredentialKind::Migrated, [THREE.to_owned(), ONE.to_owned()].as_slice())), "a migrator's password kept when its share is asked as a login alone");
    assert_eq!(got("shop_owner"), Some((CredentialKind::Login, [ONE.to_owned()].as_slice())), "the named owner login keeps the bundled migrator password");
    assert_matches!(got("portfolio"), Some((CredentialKind::Migrated, [kept, added])) if kept == TWO && formed(Generated::Password, added), "a login gaining a migrator keeps its password");
    assert_matches!(got("notes"), Some((CredentialKind::Migrated, [password, migrator])) if formed(Generated::Password, password) && formed(Generated::Password, migrator) && password != migrator);
    assert_matches!(got("files"), Some((CredentialKind::Key, [id, secret])) if formed(Generated::AccessKeyId, id) && formed(Generated::SecretAccessKey, secret), "a key's id and its secret");
    assert_eq!(after.instances.get(&cache).map(plain), held.instances.get(&cache).map(plain), "another instance's shares untouched");
    Ok(())
}

// --- [PORTED]

fn unheld() -> io::Result<NonZero<u16>> {
    let free = |port: NonZero<u16>| [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].into_iter().all(|address| TcpListener::bind((address, port.get())).is_ok());
    iter::repeat_with(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr())
        .find_map(|address| address.map(|bound| NonZero::new(bound.port()).filter(|&port| free(port))).transpose())
        .ok_or(io::ErrorKind::AddrNotAvailable)?
}

#[test]
fn every_wanted_port_takes_one_loopback_port_of_its_own() -> Result<(), Failure> {
    let was = unheld()?;
    let (first, container) = (Name::try_new("part0")?, NonZero::<u16>::MIN);
    let held = record([("part0", instance(&[], &[(container.get(), was.get())], vec![])?)])?;
    let names = (0..40).map(|index| Name::try_new(format!("part{index}"))).collect::<Result<Vec<_>, _>>()?;
    let containers = (1..=10_u16).filter_map(NonZero::new).collect::<Vec<_>>();
    let wanted = names.iter().flat_map(|name| containers.iter().map(move |&port| (name, port))).collect::<Vec<_>>();
    let (after, replaced) = assign_ports(held, iter::chain(&wanted, &wanted).copied(), &BTreeSet::new(), &BTreeSet::new())?;
    let ports = after.instances.iter().flat_map(|(name, kept)| kept.ports.iter().map(move |(&port, &loopback)| ((name.clone(), port), loopback))).collect::<BTreeMap<_, _>>();
    let loopbacks = ports.values().collect::<BTreeSet<_>>();
    assert_eq!((ports.len(), loopbacks.len(), replaced.len()), (400, 400, 0), "40 instances of 10 ports, each named twice: a port apart for each, none replaced");
    assert_eq!(ports.get(&(first, container)), Some(&was), "the kept port {was}, free, stays");
    Ok(())
}

#[rstest]
#[case::taken_on_the_ipv4_loopback(IpAddr::V4(Ipv4Addr::LOCALHOST), false, ("postgres", 5432), true)]
#[case::taken_on_the_ipv6_loopback(IpAddr::V6(Ipv6Addr::LOCALHOST), false, ("postgres", 5432), true)]
#[case::taken_by_a_container_of_the_project(IpAddr::V4(Ipv4Addr::LOCALHOST), true, ("postgres", 5432), false)]
#[case::taken_and_of_an_instance_no_command_wants(IpAddr::V4(Ipv4Addr::LOCALHOST), false, ("valkey-cache", 6379), false)]
fn a_kept_port_another_process_holds_is_replaced_where_its_instance_is_wanted(
    #[case] holder: IpAddr,
    #[case] published: bool,
    #[case] asking: (&str, u16),
    #[case] replaced: bool,
) -> Result<(), Failure> {
    let (was, postgres, server) = (unheld()?, Name::try_new("postgres")?, NonZero::<u16>::try_from(5432)?);
    let taken = TcpListener::bind((holder, was.get()))?;
    let held = record([("postgres", instance(&[], &[(server.get(), was.get())], vec![])?)])?;
    let (asked, port) = (Name::try_new(asking.0)?, NonZero::<u16>::try_from(asking.1)?);
    let (after, named) = assign_ports(held, [(&asked, port)], &published.then_some(was).into_iter().collect(), &BTreeSet::new())?;
    drop(taken);
    let now = after.instances.get(&postgres).and_then(|kept| kept.ports.get(&server)).copied();
    let want = replaced.then(|| Replaced { instance: postgres.clone(), port: server, was }).into_iter().collect::<BTreeSet<_>>();
    assert_eq!((now == Some(was), named), (!replaced, want), "kept {was}, held on {holder}, published {published}, asked {asking:?}: now {now:?}");
    Ok(())
}

#[test]
fn a_kept_port_docker_refused_is_replaced_though_its_bind_would_pass() -> Result<(), Failure> {
    let (was, postgres, server) = (unheld()?, Name::try_new("postgres")?, NonZero::<u16>::try_from(5432)?);
    let held = record([("postgres", instance(&[], &[(server.get(), was.get())], vec![])?)])?;
    let (after, replaced) = assign_ports(held, [(&postgres, server)], &BTreeSet::new(), &BTreeSet::from([was]))?;
    let now = after.instances.get(&postgres).and_then(|kept| kept.ports.get(&server)).copied();
    assert_eq!((replaced, now == Some(was)), (BTreeSet::from([Replaced { instance: postgres, port: server, was }]), false), "kept {was}, free on this computer and refused by Docker: now {now:?}");
    Ok(())
}

// --- [PROPERTIES]

fn instances() -> impl Strategy<Value = Instance> {
    let text = || any::<String>().prop_map(SecretString::from);
    let share = prop_oneof![
        text().prop_map(|password| ShareCredentials::Login { password }),
        (text(), text()).prop_map(|(password, migrator)| ShareCredentials::Migrated { password, migrator }),
        (text(), text()).prop_map(|(id, secret)| ShareCredentials::Key { id, secret }),
    ];
    let spelling = prop_oneof!["[a-z_]{1,6}", Just(Generated::AccessKeyId.to_string()), Just(Generated::SecretAccessKey.to_string())];
    let ports = btree_map(any::<NonZero<u16>>(), any::<NonZero<u16>>(), 0..3);
    (btree_map(select(SECRETS.to_vec()), text(), 0..3), ports, btree_map(spelling, share, 0..3)).prop_map(|(secrets, ports, shares)| Instance { secrets, ports, shares, ..Instance::default() })
}

proptest! {
    #[test]
    fn every_record_reads_back_as_written(instances in btree_map("[a-z](-?[a-z0-9]){0,6}", instances(), 0..4)) {
        let record = Record { instances: named(instances)? };
        prop_assert_eq!(plains(&read(&serde_json::to_vec(&record)?)?), plains(&record));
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
        let parts = rows.iter().map(|(name, placed, slots)| Ok(CredentialRequest { instance: Name::try_new(*name)?, volume: Some(placed.as_str()), secrets: slots }));
        let parts = parts.collect::<Result<Vec<_>, Refusal>>()?;
        let volumes = observed.iter().map(|name| volume(name)).collect::<BTreeSet<_>>();
        let lacked = |name: &String, slots: &[Generated]| slots.iter().copied().filter(|secret| held.get(name).is_none_or(|kept| !kept.secrets.contains_key(secret))).collect::<BTreeSet<_>>();
        let lost = wanted.iter().filter(|&(name, slots)| !lacked(name, slots).is_empty() && observed.contains(name)).map(|(name, _)| name.as_str()).collect::<BTreeSet<_>>();
        match draw_secrets(record, &parts, &volumes, StdRng::seed_from_u64(seed)) {
            Err(refused) => {
                prop_assert_eq!(refused.iter().map(|refusal| refusal.instance.as_ref()).collect::<BTreeSet<&str>>(), lost.clone(), "each lost instance, once");
                prop_assert_eq!(refused.len().get(), lost.len(), "no instance named twice");
                refused.iter().try_for_each(|refusal| -> Result<(), proptest::test_runner::TestCaseError> {
                    prop_assert_eq!(&refusal.volume, &volume(refusal.instance.as_ref()), "each with its own volume");
Ok(())
                })?;
            }
            Ok(after) => {
                prop_assert!(lost.is_empty(), "lost {:?}", lost);
                held.iter().filter(|&(name, _)| !wanted.contains_key(name)).try_for_each(|(name, kept)| -> Result<(), proptest::test_runner::TestCaseError> {
                    prop_assert_eq!(after.instances.get(&Name::try_new(name)?).map(plain), Some(plain(kept)), "unwanted `{}` unchanged", name);
Ok(())
                })?;
                wanted.iter().try_for_each(|(name, slots)| -> Result<(), proptest::test_runner::TestCaseError> {
                    let before = held.get(name).map_or_default(plain);
                    let made = after.instances.get(&Name::try_new(name)?).map_or_default(plain);
                    let ((secrets, ports, shares), (held_secrets, held_ports, held_shares)) = (made, before);
                    let (kept, added) = secrets.into_iter().partition::<BTreeMap<_, _>, _>(|(secret, _)| held_secrets.contains_key(secret));
                    prop_assert_eq!(added.keys().copied().collect::<BTreeSet<_>>(), lacked(name, slots), "`{}` draws each secret it lacked alone", name);
                    prop_assert!(added.iter().all(|(&secret, text)| formed(secret, text)), "`{}` draws each in its form: {:?}", name, added);
                    prop_assert_eq!((kept, ports, shares), (held_secrets, held_ports, held_shares), "`{}` keeps each secret it held, its ports, and its shares", name);
Ok(())
                })?;
                let names = held.keys().chain(wanted.keys()).map(String::as_str).collect::<BTreeSet<_>>();
                prop_assert_eq!(after.instances.keys().map(AsRef::<str>::as_ref).collect::<BTreeSet<&str>>(), names, "held and wanted, no other");
            }
        }
    }
}
