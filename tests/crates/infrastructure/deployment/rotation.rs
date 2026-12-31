use core::assert_matches;
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::chain;
use jiff::Timestamp;
use nonempty_collections::nebts;
use rand::{SeedableRng, rngs::StdRng};
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::hosting::ResourceKind;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::network::{Mesh, Tailnet, Wireguard};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::Outcome;
use zirbana_certificates::acme::AccountKey;
use zirbana_compute::machines::Machine;
use zirbana_declarations::{backend, environment, machine, ssh};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::requests::Unary;
use zirbana_deployment::requests::databases::Reindex;
use zirbana_deployment::rotation::{Requested, Rotated};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::{CredentialKind, CredentialRequest, Engine, Instance, Location, Member, Ownership, Record, draw_credentials, draw_secrets};
use zirbana_deployment::state::replicas::{self, Replicas, Service};
use zirbana_deployment::state::work::certificates::{AuthorityAccount, RegisteredAccount};
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_deployment::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MeshConfiguration, WireguardNetwork};
use zirbana_deployment::state::work::rotation::{Phase, PhaseProgress, Rotation};
use zirbana_deployment::state::work::workloads::Generation;
use zirbana_deployment::state::work::{Receipt, Secrets};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::catalog::Generated;
use zirbana_project_tests::document;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Request};

use crate::accounts::{SERVER, primary, serving};
use crate::aliases::HOST_KEY;
use crate::closed;
use crate::connections::key;
use crate::environments::{Checkout, lost, member, object, placed, request, runtime};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Login {
    user: String,
    password: String,
}

impl Login {
    fn new(user: &str, password: &SecretString) -> Self { Self { user: user.to_owned(), password: password.expose_secret().to_owned() } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Logins {
    used: BTreeSet<Login>,
    admitted: BTreeSet<Login>,
}

impl Logins {
    fn of(state: &Snapshot, server: &Name) -> Outcome<Self> {
        let (valid, held) = (state.valid_logins(server)?, state.services.instances.get(server).ok_or("nobody recorded the server")?);
        let administrator = Login::new(valid.administrator.user, valid.administrator.password);
        let shares = held.ownership.iter().flat_map(|ownership| ownership.shares.keys());
        let used = shares.filter_map(|share| held.login(share)).map(|(user, password)| Login::new(user, password)).chain([administrator.clone()]).collect();
        let others = chain!(&valid.former_administrator, &valid.roles, valid.clients.iter().map(|client| &client.login));
        Ok(Self { used, admitted: others.map(|login| Login::new(login.user, login.password)).chain([administrator]).collect() })
    }

    async fn recorded(checkout: &Checkout) -> Outcome<BTreeMap<String, Self>> {
        let state = checkout.state().await?;
        state.services.instances.keys().map(|server| Ok((server.to_string(), Self::of(&state, server)?))).collect()
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [ROTATIONS]

fn one_machine() -> Outcome<Checkout> { Checkout::declaring(&backend("tools").environments(environment("production").machines(closed("web")))) }

pub(crate) async fn rotate(checkout: &Checkout, requested: Requested) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
    checkout.operate("rotate", async |operator| operator.rotate(requested).await).await
}

pub(crate) async fn finish(checkout: &Checkout, requested: Requested) -> Outcome<Rotated> {
    let (rotated, failure) = rotate(checkout, requested).await?;
    failure.map_or(Ok(rotated), |failure| Err(failure.into()))
}

async fn open(checkout: &Checkout, requested: BTreeSet<Address>, progress: PhaseProgress, secrets: Option<Secrets>) -> Outcome<Uuid> {
    let request = Request { secrets, ..Request::open(Rotation { requested, .. }, progress) };
    let id = request.id;
    checkout.update(|state| state.place(&Segment::Release.into(), request)).await?;
    Ok(id)
}

fn requesting(servers: &[&str]) -> Outcome<Requested> { Ok(Requested { addresses: servers.iter().map(|server| server.parse()).collect::<Result<_, _>>()?, ..Requested::default() }) }

async fn interrupted(checkout: &Checkout, servers: &[&str]) -> Outcome<Rotated> {
    let (rotated, failure) = rotate(checkout, requesting(servers)?).await?;
    assert_matches!((rotated.phase, &failure), (Phase::Issuing, Some(_)), "nobody reaches the machine of `ledger`: {rotated}");
    Ok(rotated)
}

async fn begin_moving(checkout: &Checkout) -> Outcome {
    let (state, address) = (checkout.state().await?, Address::from(Segment::Release));
    let request = state.record(&address).and_then(record::Record::open).ok_or("no rotation is open")?;
    let progress = PhaseProgress { phase: Phase::Moving, ..request.receipt_of::<Rotation>().ok_or("the rotation has no progress")?.clone() };
    let request = Request { receipt: Some(Receipt::Rotation(progress)), ..request.clone() };
    Ok(checkout.update(|state| state.place(&address, request)).await?)
}

// --- [SERVERS]

pub(crate) fn recorded_server(name: &str, category: ResourceKind, engine: Engine, share: Option<(&str, &str)>) -> Outcome<Instance> {
    let (name, random) = (name.parse::<Name>()?, StdRng::seed_from_u64);
    let wanted = [CredentialRequest { instance: name.clone(), volume: None, secrets: &[Generated::Password] }];
    let mut drawn = draw_credentials(draw_secrets(Record::default(), &wanted, random(1))?, &name, share.map(|(share, _)| (share, CredentialKind::Login)), random(2));
    let shares = share.map(|(share, owner)| owner.parse::<Address>().map(|owner| (share.to_owned(), owner))).transpose()?.into_iter().collect();
    let ownership = Ownership { category: category.into(), engine, shares, .. };
    Ok(Instance { ownership: Some(Box::new(ownership)), ..drawn.instances.remove(&name).ok_or("nothing was drawn for the server")? })
}

async fn servers() -> Outcome<Checkout> {
    let checkout = one_machine()?;
    let cache = recorded_server("cache", ResourceKind::Cache, Engine::KeyValue(zirbana_valkey::Engine::Valkey), Some(("pages", "app:shop/cache:pages")))?;
    let ledger = recorded_server("ledger", ResourceKind::Postgres, Engine::Postgres(None), Some(("shop", "app:shop/database:db")))?;
    let ledger = Instance { members: BTreeMap::from([(Location::Machine(literal!(Id<Machine>, "web")), Member { .. })]), ..ledger };
    let main = recorded_server("main", ResourceKind::Postgres, Engine::Postgres(None), None)?;
    let stopped = serde_path_to_error::deserialize::<_, Snapshot>(json!({ "stopped": Timestamp::UNIX_EPOCH }))?;
    let recording = checkout.update(|state| {
        *state = stopped;
        state.services.instances.extend([("cache", cache), ("ledger", ledger), ("main", main)].map(|(name, server)| (literal!(Name, name).into(), server)));
    });
    recording.await?;
    checkout.place("instance:main/runtime", serving(primary(), "token", SERVER)?).await?;
    Ok(checkout)
}

fn without_machines(checkout: &Checkout) -> Outcome<Checkout> { Ok(checkout.beside(document(&backend("tools").environments(environment("production")))?)?) }

// --- [CREDENTIALS]

fn login(user: &str) -> Value { json!({ "user": user, "object": "shop", "password": format!("{user}-secret") }) }

fn replaced(role: &str, former: &str, next: &str) -> Value {
    json!({ "owners": [], "object": "shop", "role": role, "dormant": false, "credential": { "postgres": { "former": login(former), "next": login(next) } }, "generation": null })
}

fn lent(user: &str, stage: &Value) -> Value {
    let [login, reader] = [user.to_owned(), format!("{user}_read")].map(|user| json!({ "user": user, "password": format!("{user}-secret") }));
    let server = json!({ "instance": "store", "share": "shop", "content": { "database": "shop" }, "has_certificate": false });
    json!({ "generation": Uuid::new_v4(), "server": server, "credential": { "database": { "login": login, "reader": reader, "pool": null } }, "readers": null, "stage": stage })
}

fn rotated(instance: &str, destination: &Value, administrator: &Value, clients: &[Value]) -> Outcome<Secrets> {
    let service = json!({ "instance": instance, "address": format!("instance:{instance}"), "destination": destination, "administrator": administrator, "clients": clients });
    Ok(Secrets::Rotation(serde_path_to_error::deserialize(json!({ "services": [service], "machines": {}, "meshes": {} }))?))
}

fn holding(rotation: Option<Uuid>) -> Outcome<Replicas> {
    let credentials = BTreeSet::from([Generation { instance: literal!(Name, "store").into(), role: "shop".to_owned(), rotation, .. }]);
    let leaving = replicas::Member { credentials, ..member(Uuid::nil(), "machine:web", Service::Leaving { until: Timestamp::UNIX_EPOCH })? };
    Ok(Replicas { places: BTreeMap::new(), ..placed("machine:web", 0, Some(leaving))? })
}

fn shop_database(generations: &Value) -> Outcome<Snapshot> {
    let shares = ["shop", "shop_read", "left", "left_read"].map(|role| (role.to_owned(), json!({ "login": { "password": format!("{role}-secret") } })));
    let ownership = json!({ "category": "postgres", "engine": { "postgres": null }, "shares": { "shop": "app:shop/database:db", "left": "app:left/database:db" } });
    let credentials = json!({ "logins": { "shop": login("app_2") }, "generations": generations, "revoked": ["left"] });
    let store = json!({ "secrets": { "password": "postgres-secret" }, "shares": BTreeMap::from(shares), "ownership": ownership, "credentials": credentials });
    let logins = [lent("lent_1", &json!("ending")), lent("lent_2", &json!({ "active": { "copies": 1, "reservedConnections": 0 } }))];
    let lease = json!({ "terms": { "access": "write", "fields": {} }, "permit": "offered", "uses": [], "hosts": [], "logins": logins });
    let grant = json!({ "identity": Uuid::nil(), "rotation": null, "leases": [[[Uuid::nil(), "studio/production"], lease]] });
    Ok(serde_path_to_error::deserialize(json!({ "services": { "instances": { "store": store } }, "grants": { "app:shop/database:db": grant } }))?)
}

fn joined(key: char, address: Ipv4Addr) -> JoinedMesh {
    let key = format!("{key}{}=", "A".repeat(42));
    let member = ObjectReference::new::<Peer>(Identity { id: key.clone(), immutable: key }, Some(Uuid::nil()));
    let membership = Membership { member, name: "member".to_owned(), interface: "mesh".to_owned(), addresses: nebts![IpAddr::V4(address)], ranges: BTreeSet::new() };
    JoinedMesh { request: Uuid::nil(), membership }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LOGINS]

#[rstest]
#[case::without_a_rotation(false, None, &[])]
#[case::with_both_logins_of_an_open_rotation(true, Some("admin_2"), &[("app_3", "shop", true), ("reader_2", "shop_read", true)])]
fn a_promoted_server_lets_in_who_holds_a_login_and_no_role_that_rests_or_was_revoked(
    #[case] is_rotating: bool,
    #[case] former_administrator: Option<&str>,
    #[case] added: &[(&str, &str, bool)],
) -> Outcome {
    let (mut state, instance) = (shop_database(&json!({}))?, literal!(Name, "store"));
    let administrator = json!({ "former": login("postgres"), "next": login("admin_2") });
    let issued = rotated("store", &json!({ "machine": "machine:web" }), &administrator, &[replaced("shop", "app_2", "app_3"), replaced("shop_read", "shop_read", "reader_2")])?;
    let rotating = is_rotating.then(|| Request { secrets: Some(issued), ..Request::open(Rotation { .. }, PhaseProgress { phase: Phase::Issuing, .. }) });
    rotating.into_iter().for_each(|request| state.place(&Segment::Release.into(), request));

    let valid = state.valid_logins(&instance)?;
    let clients = valid.clients.iter().map(|client| (client.login.user, &*client.principal, client.acts_as_principal)).collect::<BTreeSet<_>>();
    let standing = [("app_2", "shop", true), ("lent_2", "shop_write", false), ("lent_2_read", "shop_view", false)];
    let roles = valid.roles.iter().map(|login| login.user).collect::<Vec<_>>();
    let administrators = (valid.administrator.user, valid.former_administrator.map(|login| login.user));
    assert_eq!((administrators, roles, clients), (("postgres", former_administrator), vec!["shop_read"], standing.into_iter().chain(added.iter().copied()).collect()));
    Ok(())
}

#[rstest]
#[case::the_former_login_forward(false, Phase::Complete)]
#[case::the_new_login_on_the_way_back(true, Phase::Withdrawn)]
#[tokio::test]
async fn a_rotation_lets_the_copies_leave_that_still_hold(#[case] withdraw: bool, #[case] ended: Phase) -> Outcome {
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    let secrets = rotated("store", &json!("dormant"), &Value::Null, &[replaced("shop", "app_2", "app_3")])?;
    let id = open(&checkout, BTreeSet::new(), PhaseProgress { phase: Phase::Moving, .. }, Some(secrets)).await?;
    let (services, process, leaving) = (shop_database(&json!({ "shop": id }))?.services, "app:shop/process:web".parse()?, holding(withdraw.then_some(id))?);
    let placing = checkout.update(|state| {
        state.services = services;
        state.replicas.insert(process, leaving);
    });
    placing.await?;
    let rotation = finish(&checkout, Requested { withdraw, ..Requested::default() }).await?;
    assert_eq!((rotation.phase, checkout.state().await?.replicas.is_empty()), (ended, true), "a login ended while a copy held it");
    Ok(())
}

#[rstest]
#[case::with_the_machine_of_its_server("store")]
#[case::with_its_server("another")]
#[tokio::test]
async fn a_rotation_ends_without_a_login_that_left(#[case] instance: &str) -> Outcome {
    let (checkout, services) = (one_machine()?, shop_database(&json!({}))?.services);
    let secrets = rotated(instance, &json!({ "machine": "machine:gone" }), &Value::Null, &[replaced("shop", "app_2", "app_3")])?;
    let id = open(&checkout, BTreeSet::new(), PhaseProgress { phase: Phase::Retiring, .. }, Some(secrets)).await?;
    checkout.update(|state| state.services = services).await?;
    let rotation = finish(&checkout, Requested::default()).await?;
    assert_eq!((rotation.id, rotation.phase), (id, Phase::Complete));
    Ok(())
}

#[tokio::test]
async fn a_server_that_never_heard_of_its_next_logins_keeps_the_former_ones() -> Outcome {
    let checkout = servers().await?;
    let before = Logins::recorded(&checkout).await?;
    let open = interrupted(&checkout, &["instance:cache", "instance:ledger"]).await?;
    checkout.place("operation/machine:web", lost(MachineStage::Fencing)).await?;
    let rotated = finish(&checkout, Requested::default()).await?;
    let after = Logins::recorded(&checkout).await?;
    assert_eq!((rotated.id, rotated.phase, rotated.unsupported.into_keys().collect::<Vec<_>>()), (open.id, Phase::Complete, vec!["instance:ledger/runtime".parse::<Address>()?]));
    assert_eq!(after["ledger"], before["ledger"], "programs sign in with a login their server does not know");
    assert_eq!((&after["cache"].used & &before["cache"].used, &after["cache"].admitted), (BTreeSet::new(), &after["cache"].used), "a server whose machine is there gets new logins alone");
    Ok(())
}

#[rstest]
#[case::to_its_next_logins(false, Phase::Retiring, Phase::Complete, |[_, next]: [BTreeSet<Login>; 2]| next)]
#[case::back_to_its_former_ones(true, Phase::Withdrawing, Phase::Withdrawn, |[former, _]: [BTreeSet<Login>; 2]| former)]
#[tokio::test]
async fn a_lost_machine_has_both_logins_until_it_leaves_and_every_other_server_moves(
    #[case] withdraw: bool,
    #[case] waiting: Phase,
    #[case] ended: Phase,
    #[case] choose: fn([BTreeSet<Login>; 2]) -> BTreeSet<Login>,
) -> Outcome {
    let checkout = servers().await?;
    let before = Logins::recorded(&checkout).await?;
    let open = interrupted(&checkout, &["instance:cache", "instance:ledger"]).await?;
    let Logins { used: former, admitted: both } = Logins::recorded(&checkout).await?["ledger"].clone();
    assert_eq!((&former, both.len()), (&before["ledger"].used, 2 * former.len()), "each login has a successor that nobody uses yet");
    begin_moving(&checkout).await?;
    checkout.place("operation/machine:web", lost(MachineStage::Fencing)).await?;

    let (waits, failure) = rotate(&checkout, Requested { withdraw, ..Requested::default() }).await?;
    let held = Logins::recorded(&checkout).await?;
    let used = choose([former.clone(), &both - &former]);
    assert_eq!((waits.phase, failure.is_some()), (waiting, true), "{failure:?}");
    assert_eq!(held["ledger"], Logins { used: used.clone(), admitted: both }, "the server knows both when its machine returns");
    assert_eq!(held["cache"].admitted, held["cache"].used, "a login that has ended comes back with a server that is made again meanwhile");
    assert_eq!(held["cache"].used == before["cache"].used, withdraw, "the former login is in use again once the rotation is given up");

    let alone = without_machines(&checkout)?;
    let closed = finish(&alone, Requested::default()).await?;
    let after = Logins::recorded(&alone).await?;
    assert_eq!((closed.id, closed.phase, &after["cache"]), (open.id, ended, &held["cache"]));
    assert_eq!(after["ledger"], Logins { used: used.clone(), admitted: used }, "programs moved, and their server has gone");
    Ok(())
}

#[tokio::test]
async fn a_rotation_given_up_before_its_logins_exist_leaves_no_trace_and_the_next_one_draws_others() -> Outcome {
    let checkout = servers().await?;
    let before = Logins::recorded(&checkout).await?;
    let open = interrupted(&checkout, &["instance:cache", "instance:ledger", "instance:main"]).await?;
    let given_up = Logins::recorded(&checkout).await?;
    let alone = without_machines(&checkout)?;
    let withdrawn = finish(&alone, Requested { withdraw: true, ..Requested::default() }).await?;
    assert_eq!((withdrawn.id, withdrawn.phase), (open.id, Phase::Withdrawn));
    assert_eq!(Logins::recorded(&alone).await?, before);

    let next = interrupted(&alone, &["instance:ledger"]).await?;
    let drawn = Logins::recorded(&alone).await?;
    assert_eq!((next.id == open.id, &drawn["ledger"].admitted & &given_up["ledger"].admitted), (false, before["ledger"].admitted.clone()), "only the logins in use are known to both");
    Ok(())
}

#[tokio::test]
async fn a_rotation_after_a_complete_one_replaces_every_login_again() -> Outcome {
    let checkout = servers().await?;
    let first = finish(&checkout, requesting(&["instance:cache"])?).await?;
    let former = Logins::recorded(&checkout).await?;
    let second = finish(&checkout, requesting(&["instance:cache"])?).await?;
    let after = Logins::recorded(&checkout).await?;
    assert_eq!((first.phase, second.phase, first.id == second.id), (Phase::Complete, Phase::Complete, false));
    assert_eq!((&after["cache"].admitted & &former["cache"].admitted, after["cache"].used.len()), (BTreeSet::new(), 2), "the app and the administrator");
    Ok(())
}

// --- [MACHINES]

#[rstest]
#[case::whose_successor_is_ordered(MachineStage::Replacing { former: object::<Machine>(None, "web-1"), successor: None })]
#[case::whose_archives_return(MachineStage::Returning { since: Timestamp::UNIX_EPOCH, running: BTreeSet::new() })]
#[tokio::test]
async fn a_lost_machine_keeps_its_credentials_and_stops_no_rotation(#[case] stage: MachineStage) -> Outcome {
    let (checkout, machine) = (one_machine()?, literal!(Id<Machine>, "web"));
    let web = Address::from(&machine);
    checkout.update(|state| state.hosts.insert(machine, HOST_KEY.to_owned())).await?;
    checkout.update(|state| state.place(&web.operation(), lost(stage))).await?;
    let rotated = finish(&checkout, Requested { addresses: BTreeSet::from([web.clone()]), ..Requested::default() }).await?;
    assert_eq!((rotated.phase, rotated.addresses, rotated.unsupported.into_keys().collect::<Vec<_>>()), (Phase::Complete, BTreeSet::new(), vec![web]));
    Ok(())
}

#[test]
fn a_lost_or_silent_machine_keeps_its_credentials_and_a_plan_alone_names_keys_that_clients_change() -> Outcome {
    let [network, tailnet] = [1, 2].map(|id| Segment::Mesh(Uuid::from_u128(id)));
    let production = environment("production").machines([machine("data", ssh("127.0.0.1").port(1)), machine("web", ssh("203.0.113.7"))]);
    let checkout = Checkout::declaring(&backend("tools").environments(production))?;
    let members = [(literal!(Id<Machine>, "data"), 'B', Ipv4Addr::new(10, 77, 0, 1)), (literal!(Id<Machine>, "web"), 'C', Ipv4Addr::new(10, 77, 0, 2))];
    let [data, web] = members.each_ref().map(|(machine, ..)| Address::from(machine));

    let (range, Wireguard { port, mtu, .. }) = ("10.77.0.0/24".parse()?, Wireguard { .. });
    let configuration = MeshConfiguration::Wireguard(WireguardNetwork { range, port, mtu, members: members.iter().map(|(machine, _, address)| (machine.clone(), *address)).collect(), .. });
    let account = MembershipRequest::Account(Mesh::Tailscale(Tailnet { tailnet: "example.org".parse()?, .. }));
    let recording = checkout.update(|state| {
        state.place(&network.clone().into(), Request::completed(configuration, ConnectedMesh::Peers(BTreeMap::new())));
        for (machine, key, address) in &members {
            state.hosts.insert(machine.clone(), HOST_KEY.to_owned());
            state.place(&Address::from(machine).child(network.clone()), Request::completed(MembershipRequest::Wireguard { range, address: *address }, joined(*key, *address)));
        }
        state.place(&web.child(tailnet.clone()), Request::completed(account, joined('D', Ipv4Addr::new(100, 64, 0, 1))));
        state.place(&web.operation(), lost(MachineStage::Fencing));
        let ownership = Ownership { category: ResourceKind::Cache.into(), engine: Engine::KeyValue(zirbana_valkey::Engine::Valkey), .. };
        let on = BTreeMap::from([(Location::Machine(literal!(Id<Machine>, "data")), Member { .. })]);
        let server = Instance { secrets: BTreeMap::from([(Generated::Password, "former".into())]), members: on, ownership: Some(Box::new(ownership)), .. };
        state.services.instances.insert(literal!(Name, "cache").into(), server);
    });
    let cache = "instance:cache/runtime".parse::<Address>()?;
    let rotating = async {
        recording.await?;
        let planned = checkout.operate("rotate", async |operator| operator.rotation(Requested::default()).await).await?;
        let rotated = finish(&checkout, Requested::default()).await?;
        Ok::<_, Box<dyn Error>>((planned, rotated, finish(&checkout, Requested { addresses: BTreeSet::from([cache.clone()]), ..Requested::default() }).await?))
    };
    let login = key(1).to_openssh(LineEnding::LF)?;
    let (planned, rotated, alone) = temp_env::with_var("ZIRBANA_MACHINE_DATA_KEY", Some(login.as_str()), || runtime()?.block_on(rotating))?;
    let kept = BTreeSet::from([data.child(network.clone()), web.child(network), data, web.clone(), cache.clone()]);
    let named = &kept | &BTreeSet::from([web.child(tailnet)]);
    assert_eq!((planned.addresses, planned.unsupported.into_keys().collect()), (BTreeSet::new(), named));
    assert_eq!((rotated.phase, rotated.addresses, rotated.unsupported.into_keys().collect()), (Phase::Complete, BTreeSet::new(), kept));
    assert_eq!((alone.phase, alone.unsupported.into_keys().collect::<Vec<_>>()), (Phase::Complete, vec![cache]), "nobody knew of the silence before that server was asked for");
    Ok(())
}

// --- [PHASES]

#[rstest]
#[case::while_it_ends_former_logins(&[], true)]
#[case::once_it_waits_for_a_lost_machine_alone(&["web"], false)]
#[tokio::test]
async fn an_open_rotation_blocks_others_until_only_a_lost_machine_is_left(#[case] awaited: &[&str], #[case] is_blocked: bool) -> Outcome {
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    let operator = checkout.operator()?;
    let reindexing = async || {
        let rebuilt = Reindex { environment: Target::Named(checkout.environment.clone()), database: None }.answer(&operator).await;
        rebuilt.and_then(|rebuilt| DeploymentError::all(rebuilt.failures)).map_err(|failure| failure.to_string())
    };
    let alone = reindexing().await;
    let awaited = awaited.iter().map(|machine| literal!(Id<Machine>, machine)).collect();
    open(&checkout, BTreeSet::new(), PhaseProgress { phase: Phase::Retiring, awaited, .. }, None).await?;
    let beside = reindexing().await;
    assert_eq!(beside != alone, is_blocked, "alone {alone:?}, beside a rotation {beside:?}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_that_ends_former_logins_goes_on_without_addresses_and_is_neither_replaced_nor_withdrawn() -> Outcome {
    let (checkout, addresses) = (one_machine()?, BTreeSet::from(["machine:web".parse::<Address>()?]));
    let unsupported = addresses.iter().map(|web| (web.clone(), "the former login is shared".to_owned())).collect::<BTreeMap<_, _>>();
    let progress = PhaseProgress { phase: Phase::Retiring, addresses: addresses.clone(), unsupported: unsupported.clone(), .. };
    let id = open(&checkout, addresses, progress, None).await?;
    let others = rotate(&checkout, Requested { addresses: BTreeSet::from(["machine:api".parse()?]), ..Requested::default() }).await;
    let withdrawn = rotate(&checkout, Requested { withdraw: true, ..Requested::default() }).await;
    assert_matches!((&others, &withdrawn), (Err(DeploymentError::Destination { .. }), Err(DeploymentError::Destination { .. })), "{others:?}, {withdrawn:?}");
    let finished = finish(&checkout, Requested::default()).await?;
    assert_eq!((finished.id, finished.phase, finished.unsupported), (id, Phase::Complete, unsupported));
    Ok(())
}

#[rstest]
#[case::and_nothing_was_asked(None, (Phase::Complete, true, true))]
#[case::and_may_know_the_new_key(Some(false), (Phase::Retiring, false, false))]
#[case::and_the_state_has_the_new_key(Some(true), (Phase::Complete, true, false))]
#[tokio::test]
async fn an_account_has_a_valid_key_while_its_authority_does_not_answer(#[case] begun: Option<bool>, #[case] ended: (Phase, bool, bool)) -> Outcome {
    let (checkout, account) = (one_machine()?, Address::from(Segment::Ingress).child(Segment::Certificate));
    let (former, next, addresses) = (AccountKey::generate()?, AccountKey::generate()?, BTreeSet::from([account.clone()]));
    let secrets = begun.map(|_| serde_path_to_error::deserialize(json!({ "services": [], "machines": {}, "meshes": {}, "accountKey": next }))).transpose()?.map(Secrets::Rotation);
    let progress = PhaseProgress { phase: Phase::Retiring, addresses: addresses.clone(), .. };
    let rotating = begun.map(|_| Request { secrets, ..Request::open(Rotation { requested: addresses.clone(), .. }, progress) });
    let held = begun.filter(|is_known| *is_known).map_or(former, |_| next);
    let work = AuthorityAccount { directory: "https://127.0.0.1:1/directory".to_owned(), contact: "ops@example.com".parse()?, .. };
    let registered = Outputs::confidential::<AuthorityAccount>(RegisteredAccount { id: "https://127.0.0.1:1/account/1".to_owned() }, held.clone());
    let registering = Request { outcome: Some(record::Outcome { at: Timestamp::UNIX_EPOCH, result: Ok(registered) }), ..request(Action::Create, work) };
    checkout
        .update(|state| rotating.into_iter().map(|request| (Segment::Release.into(), request)).chain([(account.clone(), registering)]).for_each(|(address, request)| state.place(&address, request)))
        .await?;

    let (rotation, failure) = rotate(&checkout, Requested { addresses, ..Requested::default() }).await?;
    let state = checkout.state().await?;
    let secrets = state.record(&account).and_then(|record| record.secrets_of::<AuthorityAccount>());
    assert_eq!(((rotation.phase, failure.is_none(), rotation.unsupported.contains_key(&account)), secrets), (ended, Some(&held)), "{failure:?}");
    Ok(())
}
