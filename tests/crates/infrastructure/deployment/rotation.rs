use core::assert_matches;
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use nonempty_collections::nebts;
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::network::Wireguard;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{Document, Project, project::Version};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::Outcome;
use zirbana_certificates::acme::AccountKey;
use zirbana_compute::machines::Machine;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::host::{DefinitionSource, Run};
use zirbana_deployment::requests::databases::Reindex;
use zirbana_deployment::requests::invoke;
use zirbana_deployment::rotation::{Requested, plan, rotate};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::Confirmation;
use zirbana_deployment::state::replicas::Replicas;
use zirbana_deployment::state::work::certificates::{AuthorityAccount, RegisteredAccount};
use zirbana_deployment::state::work::lifecycle::{LossStage, MachineLoss};
use zirbana_deployment::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MeshConfiguration, WireguardNetwork};
use zirbana_deployment::state::work::rotation::{Phase, PhaseProgress, Rotation};
use zirbana_deployment::state::work::{self, Infrastructure, Secrets};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::peers::Peer;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record};
use zirbana_terminal::capture::Capture;

use crate::accounts::standing;
use crate::aliases::HOST_KEY;
use crate::connections::key;
use crate::environments::{Checkout, runtime};

// --- [FIXTURES] ------------------------------------------------------------------------

fn server(id: &str) -> ObjectReference { ObjectReference::new::<Machine>(Identity { id: id.to_owned(), immutable: id.to_owned() }, None) }

fn one_machine() -> Outcome<Checkout> {
    let web = json!({ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } });
    let declared = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [{ "id": "environment:production", "machines": [web] }] });
    Ok(Checkout::of(Project::from_json(&serde_json::to_vec(&declared)?)?.into_document())?)
}

fn lost(machine: &Address, stage: LossStage) -> Outcome<Record<Infrastructure>> {
    let mut record = Record::<Infrastructure>::default();
    let loss = MachineLoss { since: Timestamp::UNIX_EPOCH, confirmation: Confirmation::Supplier { reason: "terminated".to_owned() }, abandons: None, resumes: None };
    record.intend(&machine.operation(), Action::Run, loss.into(), Some(stage.into()), None)?;
    Ok(record)
}

fn joined(at: Timestamp, request: MembershipRequest, key: char, address: Ipv4Addr) -> Record<Infrastructure> {
    let key = format!("{key}{}=", "A".repeat(42));
    let member = ObjectReference::new::<Peer>(Identity { id: key.clone(), immutable: key }, Some(Uuid::nil()));
    let membership = Membership { member, name: "member".to_owned(), interface: "mesh".to_owned(), addresses: nebts![IpAddr::V4(address)], ranges: BTreeSet::new() };
    standing(at, request.into(), work::Outputs::Membership(JoinedMesh { request: Uuid::nil(), membership }))
}

const fn entering(phase: Phase) -> PhaseProgress {
    PhaseProgress {
        phase,
        addresses: BTreeSet::new(),
        unsupported: BTreeMap::new(),
        interrupted: BTreeSet::new(),
        moved: BTreeSet::new(),
        awaited: BTreeSet::new(),
        consumers: BTreeMap::new(),
        unrenewed: Vec::new(),
    }
}

fn opened(requested: BTreeSet<Address>, progress: PhaseProgress) -> Outcome<(Uuid, Record<Infrastructure>)> {
    let mut record = Record::<Infrastructure>::default();
    let work = Rotation { requested, apps: BTreeSet::new(), workloads: BTreeSet::new(), lent: BTreeSet::new() };
    let id = record.intend(&Segment::Release.into(), Action::Run, work.into(), Some(progress.into()), None)?;
    Ok((id, record))
}

async fn open(trial: &Checkout, requested: BTreeSet<Address>, progress: PhaseProgress) -> Outcome<Uuid> {
    let (id, record) = opened(requested, progress)?;
    trial.update(|state| state.records.insert(Segment::Release.into(), record)).await?;
    Ok(id)
}

fn registered(key: AccountKey) -> Outcome<Record<Infrastructure>> {
    let (at, authority) = (Timestamp::UNIX_EPOCH, "https://127.0.0.1:1");
    let work = AuthorityAccount { directory: format!("{authority}/directory"), contact: "ops@example.com".parse()?, external: None };
    let outputs = Outputs::new(work::Outputs::Account(RegisteredAccount { id: format!("{authority}/account/1") })).with_secrets(Secrets::Account(key));
    let outcome = Some(record::Outcome { at, result: Ok(outputs) });
    Ok(Record { current: Some(record::Request { id: Uuid::nil(), at, action: Action::Create, work: work.into(), basis: None, outcome, .. }), .. })
}

fn login(user: &str) -> Value { json!({ "user": user, "object": "shop", "password": format!("{user}-secret") }) }

fn replaced(role: &str, former: &str, next: &str) -> Value {
    json!({ "owners": [], "object": "shop", "role": role, "dormant": false, "replacement": { "postgres": { "former": login(former), "next": login(next), "standby": "rests" } }, "generation": null })
}

fn lent(user: &str, stage: &Value) -> Value {
    let [login, reader] = [user.to_owned(), format!("{user}_read")].map(|user| json!({ "user": user, "password": format!("{user}-secret") }));
    let server = json!({ "instance": "store", "share": "shop", "content": { "database": "shop" }, "has_certificate": false });
    json!({ "generation": Uuid::new_v4(), "server": server, "credential": { "database": { "login": login, "reader": reader, "pool": null } }, "readers": null, "stage": stage })
}

fn rotated(instance: &str, destination: &Value, administrator: &Value, clients: &[Value]) -> Outcome<Secrets> {
    let service = json!({ "instance": instance, "address": format!("instance:{instance}"), "destination": destination, "administrator": administrator, "engine": "postgres", "clients": clients });
    Ok(Secrets::Rotation(serde_path_to_error::deserialize(json!({ "services": [service], "machines": {}, "meshes": {} }))?))
}

fn holding(rotation: Option<Uuid>) -> Outcome<Replicas> {
    let member = json!({
        "release": Uuid::nil(), "settings": Uuid::nil(), "fits": [], "on": "machine:web", "since": Timestamp::UNIX_EPOCH, "copies": { "numbered": 1 }, "drain": "30s", "id": "copy", "ports": {},
        "credentials": [{ "instance": "store", "role": "shop", "rotation": rotation }], "service": { "state": "leaving", "until": Timestamp::UNIX_EPOCH },
    });
    let desired = json!({ "copies": 0, "since": Timestamp::UNIX_EPOCH, "cause": "declared" });
    Ok(serde_path_to_error::deserialize(json!({ "desired": desired, "places": {}, "members": { "web": member } }))?)
}

fn shop_database(generations: &Value) -> Outcome<Snapshot> {
    let shares = ["shop", "shop_read", "left", "left_read"].map(|role| (role.to_owned(), json!({ "login": { "password": format!("{role}-secret") } })));
    let ownership = json!({ "category": "postgres", "engine": { "postgres": null }, "declared": null, "shares": { "shop": "app:shop/database:db", "left": "app:left/database:db" } });
    let credentials = json!({ "logins": { "shop": login("app_2") }, "generations": generations, "revoked": ["left"] });
    let store = json!({ "secrets": { "password": "postgres-secret" }, "shares": BTreeMap::from(shares), "ownership": ownership, "credentials": credentials });
    let logins = [lent("lent_1", &json!("ending")), lent("lent_2", &json!({ "active": { "copies": 1, "reservedConnections": 0 } }))];
    let lease = json!({ "terms": { "access": "write", "fields": {} }, "permit": "offered", "uses": [], "hosts": [], "logins": logins });
    let grant = json!({ "identity": Uuid::nil(), "rotation": null, "leases": [[[Uuid::nil(), "studio/production"], lease]] });
    Ok(serde_path_to_error::deserialize(json!({ "services": { "instances": { "store": store } }, "grants": { "app:shop/database:db": grant } }))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::without_a_rotation(false, None, &[])]
#[case::with_both_logins_of_an_open_rotation(true, Some("admin_2"), &[("app_3", "shop", true), ("reader_2", "shop_read", true)])]
fn a_promoted_server_lets_in_who_holds_a_login_and_no_role_that_rests_or_was_revoked(
    #[case] is_rotating: bool,
    #[case] former_administrator: Option<&str>,
    #[case] added: &[(&str, &str, bool)],
) -> Outcome {
    let mut state = shop_database(&json!({}))?;
    if is_rotating {
        let clients = [replaced("shop", "app_2", "app_3"), replaced("shop_read", "shop_read", "reader_2")];
        let administrator = json!({ "postgres": { "former": login("postgres"), "next": login("admin_2"), "relays": {} } });
        let (_, mut record) = opened(BTreeSet::new(), entering(Phase::Issuing))?;
        let secrets = rotated("store", &json!({ "machine": "machine:web" }), &administrator, &clients)?;
        record.latest.iter_mut().for_each(|request| request.secrets = Some(secrets.clone()));
        state.records.insert(Segment::Release.into(), record);
    }
    let instance = literal!(Name, "store");
    let valid = state.valid_logins(&instance)?;
    let clients = valid.clients.iter().map(|client| (client.login.user, &*client.principal, client.acts_as_principal)).collect::<BTreeSet<_>>();
    let standing = [("app_2", "shop", true), ("lent_2", "shop_write", false), ("lent_2_read", "shop_view", false)];
    let roles = valid.roles.iter().map(|login| login.user).collect::<Vec<_>>();
    let administrators = (valid.administrator.user, valid.former_administrator.map(|login| login.user));
    assert_eq!((administrators, roles, clients), (("postgres", former_administrator), vec!["shop_read"], standing.into_iter().chain(added.iter().copied()).collect()));
    Ok(())
}

#[rstest]
#[case::whose_writers_are_being_fenced(LossStage::Fencing)]
#[case::whose_successor_is_ordered(LossStage::Replacing { former: server("web-1") })]
#[case::whose_archives_return(LossStage::Returning { since: Timestamp::UNIX_EPOCH })]
#[tokio::test]
async fn a_lost_machine_keeps_its_credentials_and_stops_no_rotation(#[case] stage: LossStage) -> Outcome {
    let (trial, web) = (one_machine()?, "machine:web".parse::<Address>()?);
    let (machine, record) = ("machine:web".parse()?, lost(&web, stage)?);
    trial.update(|state| (state.hosts.insert(machine, HOST_KEY.to_owned()), state.operations.insert(web.clone(), record))).await?;

    let requested = Requested { addresses: BTreeSet::from([web.clone()]), ..Requested::default() };
    let (rotated, failure) = Box::pin(rotate(&Run::new("rotate", trial.host.started), &trial.document, &trial.host, &trial.environment, requested)).await?;
    assert_eq!((rotated.phase, rotated.addresses, rotated.unsupported.into_keys().collect::<Vec<_>>(), failure.is_none()), (Phase::Complete, BTreeSet::new(), vec![web], true));
    Ok(())
}

#[test]
fn a_lost_or_silent_machine_keeps_its_key_in_a_wireguard_network_and_only_a_plan_names_the_key_that_a_client_changes_itself() -> Outcome {
    let (network, tailnet) = (Segment::Mesh(Uuid::from_u128(1)), Segment::Mesh(Uuid::from_u128(2)));
    let machine = |name: &str, host: &str, port: u16| json!({ "id": format!("machine:{name}"), "capacity": { "ssh": { "host": host, "port": port } } });
    let environment = json!({ "id": "environment:production", "machines": [machine("data", "127.0.0.1", 1), machine("web", "203.0.113.7", 22)] });
    let declared = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [environment] });
    let trial = Checkout::of(Project::from_json(&serde_json::to_vec(&declared)?)?.into_document())?;
    let members: [(Id<{ Kind::Machine }>, char, Ipv4Addr); 2] = [("machine:data".parse()?, 'B', Ipv4Addr::new(10, 77, 0, 1)), ("machine:web".parse()?, 'C', Ipv4Addr::new(10, 77, 0, 2))];
    let [data, web] = members.each_ref().map(|(machine, ..)| Address::from(machine));

    let (at, range) = (trial.host.started, "10.77.0.0/24".parse()?);
    let Wireguard { port, mtu, .. } = Wireguard { .. };
    let addresses = members.iter().map(|(machine, _, address)| (machine.clone(), *address)).collect();
    let configuration = MeshConfiguration::Wireguard(WireguardNetwork { range, port, mtu, relay: None, members: addresses });
    let connected = standing(at, configuration.into(), work::Outputs::Mesh(ConnectedMesh::Peers(BTreeMap::new())));
    let account = MembershipRequest::Account(serde_path_to_error::deserialize(json!({ "tailscale.tailnet": { "tailnet": "example.org" } }))?);
    let supplied = joined(at, account, 'D', Ipv4Addr::new(100, 64, 0, 1));
    let loss = lost(&web, LossStage::Fencing)?;
    let recording = trial.update(|state| {
        state.hosts.extend(members.iter().map(|(machine, ..)| (machine.clone(), HOST_KEY.to_owned())));
        state.operations.insert(web.clone(), loss);
        state.records.extend([(network.clone().into(), connected), (web.child(tailnet.clone()), supplied)]);
        state.records.extend(
            members.iter().map(|(machine, key, address)| (Address::from(machine).child(network.clone()), joined(at, MembershipRequest::Wireguard { range, address: *address }, *key, *address))),
        );
    });
    let rotating = async {
        recording.await?;
        let planned = plan(&Run::new("rotate", at), &trial.document, &trial.host, &trial.environment, Requested::default()).await?;
        let (rotated, failure) = Box::pin(rotate(&Run::new("rotate", at), &trial.document, &trial.host, &trial.environment, Requested::default())).await?;
        failure.map_or(Ok(()), Err)?;
        Ok::<_, Box<dyn Error>>((planned, rotated))
    };
    let login = key(1).to_openssh(LineEnding::LF)?;
    let (planned, rotated) = temp_env::with_var("ZIRBANA_MACHINE_DATA_KEY", Some(login.as_str()), || runtime()?.block_on(rotating))?;
    let kept = BTreeSet::from([data.child(network.clone()), web.child(network), data, web.clone()]);
    let named = &kept | &BTreeSet::from([web.child(tailnet)]);
    assert_eq!((planned.addresses, planned.unsupported.into_keys().collect()), (BTreeSet::new(), named));
    assert_eq!((rotated.phase, rotated.addresses, rotated.unsupported.into_keys().collect()), (Phase::Complete, BTreeSet::new(), kept));
    Ok(())
}

#[rstest]
#[case::while_it_issues_logins(Phase::Issuing, &[], true)]
#[case::while_it_ends_them(Phase::Retiring, &[], true)]
#[case::once_it_waits_for_a_lost_machine_alone(Phase::Retiring, &["machine:web"], false)]
#[tokio::test]
async fn an_open_rotation_blocks_others_until_only_a_lost_machine_is_left(#[case] phase: Phase, #[case] awaited: &[&str], #[case] is_blocked: bool) -> Outcome {
    let production = Environment { id: "environment:production".parse()?, .. };
    let mut trial = Checkout::of(Document { environments: vec![production], ..Document::new(literal!(Name, "shop")) })?;
    trial.host.definition = DefinitionSource::Document(serde_json::to_vec(&trial.document)?.into());
    let reindexing = async || {
        let request = Reindex { environment: Target::Named(trial.environment.clone()), database: None };
        invoke(request, &Run::new("postgres reindex", trial.host.started), &trial.host, Capture::default).await.map(|invocation| invocation.result).map_err(|(failure, _)| failure.to_string())
    };
    let alone = reindexing().await;

    let awaited = awaited.iter().map(|machine| machine.parse::<Id<{ Kind::Machine }>>()).collect::<Result<BTreeSet<_>, _>>()?;
    open(&trial, BTreeSet::new(), PhaseProgress { awaited, ..entering(phase) }).await?;
    let beside = reindexing().await;
    assert_eq!(beside != alone, is_blocked, "alone {alone:?}, beside a rotation {beside:?}");
    Ok(())
}

#[rstest]
#[case::the_former_login_forward(false, Phase::Complete)]
#[case::the_new_login_on_the_way_back(true, Phase::Withdrawn)]
#[tokio::test]
async fn a_rotation_lets_the_copies_leave_that_still_hold(#[case] withdraw: bool, #[case] ended: Phase) -> Outcome {
    let production = Environment { id: "environment:production".parse()?, .. };
    let trial = Checkout::of(Document { environments: vec![production], ..Document::new(literal!(Name, "shop")) })?;
    let id = open(&trial, BTreeSet::new(), entering(Phase::Moving)).await?;
    let (secrets, replicas) = (rotated("store", &json!("dormant"), &Value::Null, &[replaced("shop", "app_2", "app_3")])?, holding(withdraw.then_some(id))?);
    let (services, process) = (shop_database(&json!({ "shop": id }))?.services, "app:shop/process:web".parse()?);
    let placing = trial.update(|state| {
        state.services = services;
        state.replicas.insert(process, replicas);
        state.records.values_mut().filter_map(|record| record.latest.as_mut()).for_each(|request| request.secrets = Some(secrets.clone()));
    });
    placing.await?;

    let requested = Requested { withdraw, ..Requested::default() };
    let (rotation, failure) = Box::pin(rotate(&Run::new("rotate", trial.host.started), &trial.document, &trial.host, &trial.environment, requested)).await?;
    failure.map_or(Ok(()), Err)?;
    assert_eq!((rotation.phase, trial.state().await?.replicas.is_empty()), (ended, true), "a login ended while a copy held it");
    Ok(())
}

#[rstest]
#[case::with_the_machine_of_its_server("store")]
#[case::with_its_server("another")]
#[tokio::test]
async fn a_rotation_ends_without_a_login_that_left(#[case] instance: &str) -> Outcome {
    let trial = one_machine()?;
    let (services, secrets) = (shop_database(&json!({}))?.services, rotated(instance, &json!({ "machine": "machine:gone" }), &Value::Null, &[replaced("shop", "app_2", "app_3")])?);
    let id = open(&trial, BTreeSet::new(), entering(Phase::Retiring)).await?;
    let placing = trial.update(|state| {
        state.services = services;
        state.records.values_mut().filter_map(|record| record.latest.as_mut()).for_each(|request| request.secrets = Some(secrets.clone()));
    });
    placing.await?;

    let (rotation, failure) = Box::pin(rotate(&Run::new("rotate", trial.host.started), &trial.document, &trial.host, &trial.environment, Requested::default())).await?;
    failure.map_or(Ok(()), Err)?;
    assert_eq!((rotation.id, rotation.phase), (id, Phase::Complete));
    Ok(())
}

#[tokio::test]
async fn a_rotation_that_ends_former_logins_goes_on_without_addresses_and_is_neither_replaced_nor_withdrawn() -> Outcome {
    let (trial, web) = (one_machine()?, "machine:web".parse::<Address>()?);
    let unsupported = BTreeMap::from([(web.clone(), "the former login is shared".to_owned())]);
    let progress = PhaseProgress { addresses: BTreeSet::from([web.clone()]), unsupported: unsupported.clone(), ..entering(Phase::Retiring) };
    let id = open(&trial, BTreeSet::from([web]), progress).await?;
    let request = async |requested| Box::pin(rotate(&Run::new("rotate", trial.host.started), &trial.document, &trial.host, &trial.environment, requested)).await;
    let others = request(Requested { addresses: BTreeSet::from(["machine:api".parse()?]), ..Requested::default() }).await;
    let withdrawn = request(Requested { withdraw: true, ..Requested::default() }).await;
    assert_matches!((&others, &withdrawn), (Err(DeploymentError::Destination { .. }), Err(DeploymentError::Destination { .. })), "{others:?}, {withdrawn:?}");
    let (finished, failure) = request(Requested::default()).await?;
    failure.map_or(Ok(()), Err)?;
    assert_eq!((finished.id, finished.phase, finished.unsupported), (id, Phase::Complete, unsupported));
    Ok(())
}

#[rstest]
#[case::and_nothing_was_asked(None, (Phase::Complete, true, true))]
#[case::and_may_know_the_new_key(Some(false), (Phase::Retiring, false, false))]
#[case::and_the_state_has_the_new_key(Some(true), (Phase::Complete, true, false))]
#[tokio::test]
async fn an_account_has_a_valid_key_while_its_authority_does_not_answer(#[case] begun: Option<bool>, #[case] ended: (Phase, bool, bool)) -> Outcome {
    let (trial, account) = (one_machine()?, Address::from(Segment::Ingress).child(Segment::Certificate));
    let (former, next, addresses) = (AccountKey::generate()?, AccountKey::generate()?, BTreeSet::from([account.clone()]));
    let held = if begun == Some(true) { next.clone() } else { former };
    let record = registered(held.clone())?;
    trial.update(|state| state.records.insert(account.clone(), record)).await?;
    if begun.is_some() {
        open(&trial, addresses.clone(), PhaseProgress { addresses: addresses.clone(), ..entering(Phase::Retiring) }).await?;
        let secrets = Secrets::Rotation(serde_path_to_error::deserialize(json!({ "services": [], "machines": {}, "meshes": {}, "accountKey": next }))?);
        trial.update(|state| state.records.values_mut().filter_map(|record| record.latest.as_mut()).for_each(|request| request.secrets = Some(secrets.clone()))).await?;
    }

    let requested = Requested { addresses, ..Requested::default() };
    let (rotation, failure) = Box::pin(rotate(&Run::new("rotate", trial.host.started), &trial.document, &trial.host, &trial.environment, requested)).await?;
    let state = trial.state().await?;
    let secrets = state.records.get(&account).and_then(|record| Some(record.outputs()?.secrets.clone()));
    assert_eq!(((rotation.phase, failure.is_none(), rotation.unsupported.contains_key(&account)), secrets), (ended, Some(Secrets::Account(held))), "{failure:?}");
    Ok(())
}
