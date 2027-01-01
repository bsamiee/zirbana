use core::assert_matches;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rstest::rstest;
use zirbana::hosting::ResourceKind;
use zirbana::literal;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::FailureClass;
use zirbana_deployment::state::logins::{AccessKey, Credential, Login, PasswordLogin};
use zirbana_deployment::state::record::{Instance, Location, Ownership, Pooler, Record, assign_ports};
use zirbana_placement::catalog::ServiceEngine;

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SECRETS]

#[rstest]
#[case::of_an_administrator(ServiceEngine::Postgres)]
#[case::of_encrypted_buckets(ServiceEngine::ObjectStorage(zirbana_object_storage::Engine::Seaweedfs))]
fn a_secret_is_drawn_once_and_never_over_a_volume_written_under_a_lost_one(#[case] engine: ServiceEngine) -> Outcome {
    let mut server = Instance::default();
    assert_matches!(server.require_secret(engine, Some("ledger")), Err(refusal) if refusal.class() == FailureClass::Refused);
    server.require_secret(engine, None)?;
    server.initialize(engine);
    let drawn = server.clone();
    server.require_secret(engine, Some("ledger"))?;
    server.initialize(engine);
    assert_eq!(server, drawn, "a server that knows its secret keeps it");
    Ok(())
}

#[test]
fn a_share_keeps_its_credential_and_data_until_its_server_takes_another_kind() {
    let [key, password] = [Credential::Key(AccessKey::generate()), Credential::Password(PasswordLogin::generate("shop".to_owned()))].map(Login::new);
    let revoked = Login { is_revoked: true, ..key.clone() };
    let ownership = Ownership { category: ResourceKind::Bucket.into(), engine: ServiceEngine::ObjectStorage(zirbana_object_storage::Engine::Seaweedfs), .. };
    let logins = [("blog", &revoked), ("docs", &revoked), ("shop", &password)].map(|(share, login)| (share.to_owned(), login.clone()));
    let mut server = Instance { logins: logins.into(), ownership: Some(Box::new(ownership)), .. };
    ["blog", "shop", "wiki"].into_iter().for_each(|share| server.issue(share, share, [share.to_owned()]));
    let [blog, docs, shop] = ["blog", "docs", "shop"].map(|share| server.logins.get(share));
    assert_eq!((blog, docs), (Some(&Login { object: "blog".to_owned(), ..key }), Some(&revoked)), "a login is open again once an app asks for it");
    assert_eq!(shop.map(|login| login.data == password.data), Some(false), "another kind of credential opens other data");
    assert_eq!(["shop", "wiki"].map(|share| server.key(share).is_some()), [true; 2], "the server takes no password");
}

// --- [PORTS]

#[rstest]
#[case::nobody_has_it(&[], &[], &[], [1, 3, 4])]
#[case::its_own_container_has_it(&[1], &[], &[1], [1, 3, 4])]
#[case::docker_refused_it(&[], &[1], &[], [3, 4, 5])]
#[case::a_stranger_has_it(&[], &[], &[1, 3], [4, 5, 6])]
#[tokio::test]
async fn a_recorded_port_moves_only_when_docker_or_a_stranger_has_it(#[case] published: &[u16], #[case] refused: &[u16], #[case] taken: &[u16], #[case] want: [u16; 3]) -> Outcome {
    let port = |number: u16| NonZero::<u16>::try_from(number);
    let ports = |numbers: &[u16]| numbers.iter().copied().map(port).collect::<Result<BTreeSet<_>, _>>();
    let recorded = BTreeMap::from([("blog", port(1)?), ("docs", port(1)?), ("wiki", port(2)?)]);
    let reserve = async |port: NonZero<u16>| Ok::<_, !>((!taken.contains(&port.get())).then_some(()));
    let candidates = (1..=6).map(port).collect::<Result<Vec<_>, _>>()?;
    let Ok((assigned, _)) = assign_ports(&recorded, ["blog", "docs", "shop"], &ports(published)?, &ports(refused)?, candidates, reserve).await;
    assert_eq!(["blog", "docs", "shop"].map(|slot| assigned.get(slot).copied().map(NonZero::get)), want.map(Some), "servers recorded on one port part, and the port of `wiki` stays free for it");
    Ok(())
}

#[test]
fn a_pooler_holds_its_port_on_its_own_machine_alone() {
    let ports = [NonZero::<u16>::MIN, NonZero::<u16>::MAX];
    let machines = [literal!(Id<Machine>, "web"), literal!(Id<Machine>, "db"), literal!(Id<Machine>, "api")];
    let poolers = iter::zip(&machines, ports).map(|(machine, port)| (Location::Machine(machine.clone()), Pooler { port, .. })).collect();
    let record = Record { instances: [(literal!(Name, "ledger").into(), Instance { poolers, .. })].into() };
    let held = machines.map(|machine| record.ports(Some(machine.name())).into_values().collect_vec());
    assert_eq!(held, [vec![NonZero::<u16>::MIN], vec![NonZero::<u16>::MAX], Vec::new()]);
}
