use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::{NonZero, TryFromIntError};
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;

use bollard::models::Volume;
use proptest::collection::{btree_map, btree_set};
use proptest::prelude::{Just, Strategy, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::{select, subsequence};
use rand::SeedableRng;
use rand::rngs::StdRng;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use zirbana::decoding::read;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_deployment::record::{CredentialKind, CredentialRequest, Instance, Record, Replaced, ShareCredentials, assign_ports, draw_credentials, draw_secrets};
use zirbana_deployment::{DeploymentError, RecordError, site_configuration};
use zirbana_placement::catalog::Generated;

mod incus;
mod journal;
mod peering;
mod provisioning;
mod retirement;

// --- [CONSTANTS] -----------------------------------------------------------------------

const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

const TWO: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

const FIVE: &str = "m2Xp8Gd5Sj1Wq7Fb4Ln0Vz6Hk3Tr9YcA";

const SECRETS: [Generated; 4] = [Generated::Password, Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error(transparent)]
    Zero(#[from] TryFromIntError),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn volume(instance: &str) -> String { format!("zirbana.tools.local.{instance}") }

fn instance(secrets: &[(Generated, &str)], ports: &[(u16, u16)], shares: Vec<(&str, ShareCredentials)>) -> Result<Instance, TryFromIntError> {
    let ports = ports.iter().map(|&(container, loopback)| Ok((NonZero::try_from(container)?, NonZero::try_from(loopback)?))).collect::<Result<_, TryFromIntError>>()?;
    let shares = shares.into_iter().map(|(native_name, share)| (native_name.to_owned(), share)).collect();
    Ok(Instance { secrets: secrets.iter().map(|&(secret, text)| (secret, text.into())).collect(), ports, shares, ..Instance::default() })
}

fn record<const N: usize>(instances: [(&str, Instance); N]) -> Result<Record, InvalidValue> {
    Ok(Record { instances: instances.into_iter().map(|(name, instance)| Ok((Name::try_new(name)?, instance))).collect::<Result<_, InvalidValue>>()? })
}

fn named(instances: BTreeMap<String, Instance>) -> Result<BTreeMap<Name, Instance>, InvalidValue> { instances.into_iter().map(|(name, instance)| Ok((Name::try_new(name)?, instance))).collect() }

fn exposed(share: &ShareCredentials) -> (CredentialKind, Vec<String>) {
    let (holds, texts) = match share {
        ShareCredentials::Login { password } => (CredentialKind::Login, vec![password]),
        ShareCredentials::Key { id, secret } => (CredentialKind::Key, vec![id, secret]),
    };
    (holds, texts.into_iter().map(|text| text.expose_secret().to_owned()).collect())
}

fn plain(instance: &Instance) -> (BTreeMap<Generated, String>, BTreeMap<NonZero<u16>, NonZero<u16>>, BTreeMap<String, (CredentialKind, Vec<String>)>) {
    let texts = instance.secrets.iter().map(|(&secret, text)| (secret, text.expose_secret().to_owned())).collect();
    (texts, instance.ports.clone(), instance.shares.iter().map(|(native_name, share)| (native_name.clone(), exposed(share))).collect())
}

// --- [FORMS]

fn formed(secret: Generated, text: &str) -> bool {
    let (length, class): (usize, fn(&char) -> bool) = match secret {
        Generated::Password | Generated::SecretAccessKey => (32, char::is_ascii_alphanumeric),
        Generated::AccessKeyId => (32, |character| character.is_ascii_digit() || character.is_ascii_uppercase()),
        Generated::KeyEncryptionKey => (64, |character| matches!(character, '0'..='9' | 'a'..='f')),
    };
    text.len() == length && text.chars().all(|character| class(&character))
}

// --- [READ]

#[test]
fn a_record_stating_one_port_twice_is_refused_at_its_path() {
    let decoded = read::<Record>(br#"{"instances":{"postgres":{"secrets":{},"ports":{"5432":49153,"5432":49160},"shares":{}}}}"#);
    assert_matches!(&decoded, Err(refused) if refused.path().to_string() == "instances.postgres.ports" && refused.inner().to_string().contains("duplicate key"));
}

// --- [DRAWN]

#[rstest]
#[case::password(Generated::Password)]
#[case::access_key_id(Generated::AccessKeyId)]
#[case::secret_access_key(Generated::SecretAccessKey)]
#[case::key_encryption_key(Generated::KeyEncryptionKey)]
fn each_drawn_secret_has_its_own_value_and_consumer_format(#[case] word: Generated) -> Result<(), Failure> {
    let names = [Name::try_new("gallery")?, Name::try_new("imports")?, Name::try_new("ledger")?];
    let parts = names.clone().map(|instance| CredentialRequest { instance, volume: None, secrets: slice::from_ref(&word) });
    let after = draw_secrets(Record::default(), &parts, &BTreeSet::new(), StdRng::seed_from_u64(286))?;
    let texts = after.instances.values().filter_map(|held| held.secrets.get(&word)).map(ExposeSecret::expose_secret).collect::<BTreeSet<_>>();
    assert_eq!(after.instances.keys().collect::<BTreeSet<_>>(), names.iter().collect::<BTreeSet<_>>(), "each instance gets a {word}");
    assert_eq!(texts.len(), names.len(), "independent instances each get a distinct {word}");
    assert!(texts.iter().all(|text| formed(word, text)), "each {word} has the format its consumer accepts");
    Ok(())
}

// --- [SHARED]

#[test]
fn a_share_keeps_each_secret_it_holds_and_draws_each_secret_its_ask_lacks() -> Result<(), Failure> {
    let (postgres, cache) = (Name::try_new("postgres")?, Name::try_new("valkey-cache")?);
    let held = record([
        ("postgres", instance(&[(Generated::Password, ONE)], &[], vec![("blog", ShareCredentials::Login { password: FIVE.into() }), ("portfolio", ShareCredentials::Login { password: TWO.into() })])?),
        ("valkey-cache", instance(&[(Generated::Password, FIVE)], &[], vec![("portfolio_cache", ShareCredentials::Login { password: ONE.into() })])?),
    ])?;
    let asked = [("portfolio", CredentialKind::Login), ("files", CredentialKind::Key)];
    let after = draw_credentials(held.clone(), &postgres, asked, StdRng::seed_from_u64(286));
    let shares = after.instances.get(&postgres).map_or_default(|kept| kept.shares.iter().map(|(native_name, share)| (native_name.as_str(), exposed(share))).collect::<BTreeMap<_, _>>());
    let got = |native_name: &str| shares.get(native_name).map(|(holds, texts)| (*holds, texts.as_slice()));
    assert_eq!(shares.keys().copied().collect::<Vec<_>>(), ["blog", "files", "portfolio"], "each share held or asked, no other");
    assert_eq!(got("blog"), Some((CredentialKind::Login, [FIVE.to_owned()].as_slice())), "a share no ask names kept");
    assert_eq!(got("portfolio"), Some((CredentialKind::Login, [TWO.to_owned()].as_slice())), "a held login keeps its password when asked again");
    assert_matches!(got("files"), Some((CredentialKind::Key, [id, secret])) if formed(Generated::AccessKeyId, id) && formed(Generated::SecretAccessKey, secret), "a key's id and its secret");
    assert_eq!(after.instances.get(&cache).map(plain), held.instances.get(&cache).map(plain), "another instance's shares untouched");
    Ok(())
}

// --- [PORTED]

#[test]
fn every_wanted_port_takes_one_loopback_port_of_its_own() -> Result<(), Failure> {
    let owner = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let was = NonZero::<u16>::try_from(owner.local_addr()?.port())?;
    let names = [Name::try_new("blog")?, Name::try_new("shop")?];
    let containers = [NonZero::<u16>::try_from(8000)?, NonZero::try_from(8443)?, NonZero::try_from(9090)?];
    let [first, second] = &names;
    let [container, ..] = containers;
    let prior = instance(&[], &[(container.get(), was.get())], vec![])?;
    let held = record([(first.as_ref(), prior.clone()), (second.as_ref(), prior)])?;
    let wanted = names.iter().flat_map(|name| containers.iter().map(move |&port| (name, port))).collect::<Vec<_>>();
    let (after, replaced) = assign_ports(held, iter::chain(&wanted, &wanted).copied(), &BTreeSet::from([was]), &BTreeSet::new())?;
    let ports = after.instances.iter().flat_map(|(name, kept)| kept.ports.iter().map(move |(&port, &loopback)| ((name, port), loopback))).collect::<BTreeMap<_, _>>();
    assert_eq!(ports.keys().copied().collect::<BTreeSet<_>>(), wanted.into_iter().collect::<BTreeSet<_>>(), "both apps get every requested port despite asking twice");
    assert_eq!(ports.values().collect::<BTreeSet<_>>().len(), ports.len(), "each publisher gets a distinct loopback port");
    assert_eq!(ports.iter().filter(|((_, port), bound)| *port == container && **bound == was).count(), 1, "one existing publisher keeps the contested port");
    let displaced = names.iter().filter(|&name| ports.get(&(name, container)) != Some(&was)).cloned();
    assert_eq!(replaced, displaced.map(|instance| Replaced { instance, port: container, was }).collect(), "the duplicate assignment identifies the displaced publisher");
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
    let taken = TcpListener::bind((holder, 0))?;
    let (was, postgres, server) = (NonZero::<u16>::try_from(taken.local_addr()?.port())?, Name::try_new("postgres")?, NonZero::<u16>::try_from(5432)?);
    let held = record([("postgres", instance(&[], &[(server.get(), was.get())], vec![])?)])?;
    let (asked, port) = (Name::try_new(asking.0)?, NonZero::<u16>::try_from(asking.1)?);
    let (after, named) = assign_ports(held, [(&asked, port)], &published.then_some(was).into_iter().collect(), &BTreeSet::new())?;
    let now = after.instances.get(&postgres).and_then(|kept| kept.ports.get(&server)).copied();
    let want = replaced.then(|| Replaced { instance: postgres.clone(), port: server, was }).into_iter().collect::<BTreeSet<_>>();
    assert_matches!(now, Some(assigned) if (assigned != was) == replaced, "the prior binding is replaced only for a requested unpublished port held on {holder}");
    assert_eq!(named, want, "replacement identifies the instance, container port and previous loopback port");
    Ok(())
}

#[test]
fn a_docker_refusal_overrides_an_existing_publisher() -> Result<(), Failure> {
    let publisher = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let (was, postgres, server) = (NonZero::try_from(publisher.local_addr()?.port())?, Name::try_new("postgres")?, NonZero::<u16>::try_from(5432)?);
    let held = record([("postgres", instance(&[], &[(server.get(), was.get())], vec![])?)])?;
    let (after, replaced) = assign_ports(held, [(&postgres, server)], &BTreeSet::from([was]), &BTreeSet::from([was]))?;
    let now = after.instances.get(&postgres).and_then(|kept| kept.ports.get(&server)).copied();
    assert_matches!(now, Some(assigned) if assigned != was, "a new loopback port replaces the one Docker refused");
    assert_eq!(replaced, BTreeSet::from([Replaced { instance: postgres, port: server, was }]), "the refusal records the actual replaced binding");
    Ok(())
}

// --- [RETAINED_VOLUMES] ----------------------------------------------------------------

#[test]
fn retained_volume_identity_requires_the_same_observed_creation_time() {
    let volume = volume("postgres");
    let expected = jiff::Timestamp::constant(1_795_592_607, 0);
    let replacement = jiff::Timestamp::constant(1_795_593_018, 0);
    let initialized = Instance { volume_created_at: Some(expected), system_identifier: Some(7769), ..Instance::default() };
    let interrupted = Instance { volume_created_at: Some(expected), ..Instance::default() };
    let present = |created: Option<jiff::Timestamp>| Some(Volume { created_at: created.map(|created| created.to_string()), ..Volume::default() });
    [
        (&initialized, present(Some(expected)), false),
        (&initialized, present(Some(replacement)), true),
        (&initialized, present(None), true),
        (&initialized, None, true),
        (&interrupted, None, true),
        (&interrupted, present(Some(expected)), false),
        (&Instance::default(), None, false),
    ]
    .into_iter()
    .for_each(|(instance, observed, refused)| {
        let conflict = instance.volume_conflict(&volume, observed.as_ref());
        assert_eq!(conflict.is_some(), refused, "recorded creation {:?}, cluster identity {:?}, observed {observed:?}", instance.volume_created_at, instance.system_identifier);
        assert!(conflict.is_none_or(|reason| reason.contains(&volume)));
    });
}

// --- [PROPERTIES]

fn instances() -> impl Strategy<Value = Instance> {
    let text = || any::<String>().prop_map(SecretString::from);
    let share = prop_oneof![text().prop_map(|password| ShareCredentials::Login { password }), (text(), text()).prop_map(|(id, secret)| ShareCredentials::Key { id, secret }),];
    let native_name = prop_oneof!["[a-z_]{1,6}", Just(Generated::AccessKeyId.to_string()), Just(Generated::SecretAccessKey.to_string())];
    let ports = btree_map(any::<NonZero<u16>>(), any::<NonZero<u16>>(), 0..3);
    (btree_map(select(SECRETS.to_vec()), text(), 0..3), ports, btree_map(native_name, share, 0..3)).prop_map(|(secrets, ports, shares)| Instance { secrets, ports, shares, ..Instance::default() })
}

proptest! {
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
        let parts = parts.collect::<Result<Vec<_>, InvalidValue>>()?;
        let volumes = observed.iter().map(|name| volume(name)).collect::<BTreeSet<_>>();
        let lacked = |name: &String, slots: &[Generated]| slots.iter().copied().filter(|secret| held.get(name).is_none_or(|kept| !kept.secrets.contains_key(secret))).collect::<BTreeSet<_>>();
        let lost = wanted.iter().filter(|&(name, slots)| !lacked(name, slots).is_empty() && observed.contains(name)).map(|(name, _)| name.as_str()).collect::<BTreeSet<_>>();
        match draw_secrets(record, &parts, &volumes, StdRng::seed_from_u64(seed)) {
            Err(refused) => {
                let RecordError::Retained(reasons) = refused else { return Err(proptest::test_runner::TestCaseError::fail(refused.to_string())) };
                prop_assert_eq!(reasons.len().get(), lost.len(), "each lost instance, once");
                prop_assert!(lost.iter().all(|name| reasons.iter().any(|reason| reason.contains(&volume(name)))), "each with its own volume: {:?}", reasons);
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

// --- [PUBLISHED_CONFIGURATION]

#[test]
fn a_file_server_publishes_no_password_and_refuses_a_secret_setting() -> Result<(), Box<dyn core::error::Error>> {
    let declared = |settings: &str| {
        let text = format!(
            r#"{{"schema":"{}","backend":"tools","apps":[{{"id":"app:docs","source":{{"files":{{"folder":"public"}}}},"resources":{{"db":{{"postgres":{{}}}}}},"settings":{{{settings}}}}}]}}"#,
            env!("CARGO_PKG_VERSION")
        );
        read::<Document>(text.as_bytes())
    };
    let values = || Ok::<_, InvalidValue>([("ZIRBANA_DB_HOST".parse()?, "db.internal".into()), ("ZIRBANA_DB_PASSWORD".parse()?, ONE.into()), ("ZIRBANA_DB_URL".parse()?, ONE.into())]);
    let open = declared(r#""title":"public website""#)?;
    let app = open.apps.first().ok_or("the docs app")?;
    let published = read::<BTreeMap<String, String>>(&site_configuration(app, None, values()?)?)?;
    assert_eq!(published, BTreeMap::from([("ZIRBANA_DB_HOST".to_owned(), "db.internal".to_owned()), ("ZIRBANA_TITLE".to_owned(), "public website".to_owned())]));

    let closed = declared(r#""privateKey":{"secret":{}}"#)?;
    let refused = closed.apps.first().ok_or("the docs app")?;
    assert_matches!(site_configuration(refused, None, values()?), Err(DeploymentError::Refused { refusals, .. }) if refusals.iter().all(|refusal| refusal.at.to_string() == "`app:docs` settings.privateKey"));
    Ok(())
}
