use core::net::{IpAddr, Ipv4Addr};
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use nonempty_collections::nebts;
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::hosting::ResourceKind;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::network::{Mesh, Tailnet};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::Outcome;
use zirbana_certificates::acme::AccountKey;
use zirbana_compute::machines::Machine;
use zirbana_declarations::{Backend, backend, environment, machine, ssh};
use zirbana_deployment::plan::report::PartialPlan;
use zirbana_deployment::rotation::{Course, Requested, Rotated};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::logins::{Credential, Login, PasswordLogin, Phase, Renewal};
use zirbana_deployment::state::record::{Engine, Instance, Location, Member, Ownership};
use zirbana_deployment::state::replicas::{self, Replicas, Service};
use zirbana_deployment::state::work::certificates::AuthorityAccount;
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_deployment::state::work::meshes::{JoinedMesh, MembershipRequest};
use zirbana_deployment::state::work::rotation::{PhaseProgress, ReplacedCredentials, Rotation};
use zirbana_deployment::state::work::workloads::Generation;
use zirbana_deployment::state::work::{Infrastructure, Receipt, Secrets};
use zirbana_deployment::{DeploymentError, FailureClass, RemovalSelection};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::postgres::EngineRole;
use zirbana_project_tests::document;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Open, Record, Request, State};

use crate::aliases::HOST_KEY;
use crate::closed;
use crate::connections::key;
use crate::environments::{Checkout, is_refused, lost, member, object, placed, request, runtime};

// --- [VALUES] --------------------------------------------------------------------------

const ROTATION: Uuid = Uuid::from_u128(3);
const SERVERS: [(&str, Option<&str>); 3] = [("cache", None), ("ledger", Some("web")), ("rows", Some("api"))];
const MACHINES: [&str; 2] = ["api", "web"];
const MIGRATOR: &str = "shop_owner";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn rotate(checkout: &Checkout, requested: Requested) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
    checkout.operate("rotate", async |operator| operator.rotate(requested).await).await
}

pub(crate) async fn finish(checkout: &Checkout, requested: Requested) -> Outcome<Rotated> {
    let (rotated, failure) = rotate(checkout, requested).await?;
    failure.map_or(Ok(rotated), |failure| Err(failure.into()))
}

fn admitted(state: &Snapshot) -> Outcome<(String, BTreeSet<(String, String, bool)>)> {
    let server = literal!(Name, "store");
    let valid = state.valid_logins(&server)?;
    let own = iter::chain(&valid.roles, &valid.former_administrator).map(|login| (login.user, login.user, true));
    let clients = valid.clients.iter().map(|client| (client.login.user, &*client.principal, client.acts_as_principal));
    Ok((valid.administrator.user.to_owned(), own.chain(clients).map(|(user, role, is_own)| (user.to_owned(), role.to_owned(), is_own)).collect()))
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [ROTATIONS]

fn tools(machines: &[&str]) -> Backend { backend("tools").environments(environment("production").machines(machines.iter().map(|name| closed(name)))) }
fn withdrawing() -> Requested { Requested { course: Course::Withdraw, ..Requested::default() } }

fn requesting(addresses: impl IntoIterator<Item: AsRef<str>>) -> Outcome<Requested> {
    let addresses = addresses.into_iter().map(|address| address.as_ref().parse()).collect::<Result<_, _>>()?;
    Ok(Requested { course: Course::Renew(addresses), ..Requested::default() })
}

async fn open(checkout: &Checkout, progress: PhaseProgress, replaced: ReplacedCredentials) -> Outcome {
    let state = State::Open(Open { secrets: Some(Secrets::Rotation(replaced)), .. });
    let request = Request { id: ROTATION, state, ..Request::open(Rotation { .. }, progress) };
    Ok(checkout.update(|state| state.place(&Segment::Release.into(), request)).await?)
}

// --- [SERVERS]

pub(crate) fn record_server<'state>(state: &'state mut Snapshot, name: &str, on: Option<&str>, engine: Engine, roles: &[&str]) -> Outcome<&'state mut Instance> {
    let name = name.parse::<Name>()?;
    let server = state.services.instances.entry(name.into()).or_default();
    server.initialize(&engine);
    let (category, kind) = if matches!(engine, Engine::Postgres(_)) { (ResourceKind::Postgres, "database") } else { (ResourceKind::Cache, "cache") };
    let shares = roles.iter().take(1).map(|share| Ok(((*share).to_owned(), format!("app:{share}/{kind}:{share}").parse()?))).collect::<Outcome<_>>()?;
    server.members = on.map(|machine| (Location::Machine(literal!(Id<Machine>, machine)), Member { .. })).into_iter().collect();
    server.ownership = Some(Box::new(Ownership { category: category.into(), engine, shares, .. }));
    roles.iter().take(1).for_each(|share| server.issue(share, share, roles.iter().map(ToString::to_string)));
    Ok(server)
}

async fn servers() -> Outcome<Checkout> {
    let stopped = Checkout::declaring(&tools(&[]))?;
    stopped.remove(RemovalSelection::Workloads).await?;
    let recording = stopped.update(|state| -> Outcome {
        state.hosts.extend(MACHINES.map(|machine| (literal!(Id<Machine>, machine), HOST_KEY.to_owned())));
        let recorded = [(Engine::KeyValue(zirbana_valkey::Engine::Valkey), &["pages"][..]), (Engine::Postgres(None), &["shop", "shop_mover"]), (Engine::Postgres(None), &["blog"])];
        iter::zip(SERVERS, recorded).try_for_each(|((name, on), (engine, roles))| record_server(state, name, on, engine, roles).map(drop))
    });
    recording.await??;
    Ok(stopped.beside(document(&tools(&MACHINES))?)?)
}

fn shop_database(state: &mut Snapshot, phase: Option<Phase>) -> Outcome {
    let server = record_server(state, "store", None, Engine::Postgres(None), &["shop", MIGRATOR, "shop_read", "wiki", "wiki_read"])?;
    server.logins.iter_mut().filter(|(role, _)| role.starts_with("wiki")).for_each(|(_, login)| login.is_revoked = true);
    let logins = server.logins.iter_mut().map(|(role, login)| (role.as_str(), login)).chain(server.administrator.iter_mut().map(|login| ("postgres", login)));
    for (role, login) in logins.filter(|(_, login)| !login.is_revoked) {
        let user = if role == MIGRATOR { role.to_owned() } else { format!("{role}_next") };
        let credential = Credential::Password(PasswordLogin::generate(user));
        login.next = phase.map(|phase| Renewal { credential, generation: ROTATION, phase, owners: BTreeSet::from([Segment::Release.into()]), .. });
    }
    Ok(())
}

// --- [CREDENTIALS]

fn lent(user: &str, stage: &Value) -> Value {
    let [login, reader] = [user.to_owned(), format!("{user}_read")].map(|user| json!({ "user": user, "password": "lent" }));
    let server = json!({ "instance": "store", "share": "shop", "content": { "database": "shop" }, "has_certificate": false });
    json!({ "generation": Uuid::new_v4(), "server": server, "credential": { "database": { "login": login, "reader": reader, "pool": null } }, "readers": null, "stage": stage })
}

fn account(key: AccountKey) -> Outcome<Request<Infrastructure>> {
    let work = AuthorityAccount { directory: "https://127.0.0.1:1/directory".to_owned(), contact: "ops@example.com".parse()?, .. };
    let outputs = Outputs::confidential::<AuthorityAccount>("https://127.0.0.1:1/account/1".to_owned(), key);
    Ok(Request { state: State::Completed { at: Timestamp::UNIX_EPOCH, outputs }, ..request(Action::Create, work) })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LOGINS]

#[rstest]
#[case::at_rest(None, "", None)]
#[case::while_nobody_has_the_next_logins(Some(Phase::Issuing), "", Some("_next"))]
#[case::while_programs_move(Some(Phase::Moving), "_next", Some(""))]
#[case::while_former_logins_end(Some(Phase::Retiring), "_next", Some(""))]
#[case::while_programs_return(Some(Phase::Returning), "", Some("_next"))]
#[case::while_the_next_logins_end(Some(Phase::Withdrawing), "", Some("_next"))]
fn a_promoted_server_lets_in_every_login_somebody_holds_and_a_recovered_one_those_a_rotation_ends_with(#[case] phase: Option<Phase>, #[case] used: &str, #[case] other: Option<&str>) -> Outcome {
    let logins = [lent("lent_1", &json!("ending")), lent("lent_2", &json!({ "active": { "copies": 1, "reservedConnections": 0 } }))];
    let lease = json!({ "terms": { "access": "write", "fields": {} }, "permit": "offered", "uses": [], "hosts": [], "logins": logins });
    let grant = json!({ "identity": Uuid::nil(), "rotation": null, "leases": [[[Uuid::nil(), "studio/production"], lease]] });
    let mut state = serde_path_to_error::deserialize::<_, Snapshot>(json!({ "grants": { "app:shop/database:db": grant } }))?;
    shop_database(&mut state, phase)?;

    let own = |user: String, role: &str| (user, role.to_owned(), true);
    let roles = |side: &str| ["shop", "shop_read"].map(|role| own(format!("{role}{side}"), role));
    let borrowed = [("lent_2", "shop_write"), ("lent_2_read", "shop_view")].map(|(user, role)| (user.to_owned(), role.to_owned(), false));
    let lasting = borrowed.into_iter().chain(roles(used)).collect::<BTreeSet<_>>();
    let ending = other.into_iter().flat_map(|side| iter::chain(roles(side), [own(format!("postgres{side}"), &format!("postgres{side}"))])).collect::<BTreeSet<_>>();
    let migrator = |is_known: bool| is_known.then(|| own(MIGRATOR.to_owned(), MIGRATOR)).into_iter().collect::<BTreeSet<_>>();
    assert_eq!(admitted(&state)?, (format!("postgres{used}"), &(&lasting | &ending) | &migrator(true)));

    let server = state.services.instances.get_mut(&literal!(Name, "store")).ok_or("the server is not recorded")?;
    let metrics = server.engine_logins(EngineRole::Reader).into_iter().map(|(database, login)| (database, login.user));
    assert_eq!(metrics.collect::<Vec<_>>(), [("shop".to_owned(), format!("shop_read{used}"))], "who reads the metrics of the database, as nobody revoked it");
    *server = server.recoverable();
    assert_eq!(admitted(&state)?, (format!("postgres{used}"), &lasting | &migrator(phase.is_none())), "a volume keeps no password that changes in place");
    Ok(())
}

#[rstest]
#[case::the_former_login_forward(Requested::default(), None, Phase::Complete)]
#[case::the_new_login_on_the_way_back(withdrawing(), Some(ROTATION), Phase::Withdrawn)]
#[tokio::test]
async fn a_rotation_lets_the_copies_leave_that_still_hold(#[case] requested: Requested, #[case] rotation: Option<Uuid>, #[case] ended: Phase) -> Outcome {
    let checkout = Checkout::declaring(&tools(&[]))?;
    open(&checkout, PhaseProgress { phase: Phase::Moving, .. }, ReplacedCredentials::default()).await?;
    let credentials = BTreeSet::from([Generation { instance: literal!(Name, "store").into(), role: "shop".to_owned(), rotation, .. }]);
    let leaving = replicas::Member { credentials, ..member(Uuid::nil(), "machine:web", Service::Leaving { until: Timestamp::UNIX_EPOCH })? };
    let copies = Replicas { places: BTreeMap::new(), ..placed("machine:web", 0, Some(leaving))? };
    let placing = checkout.update(|state| -> Outcome {
        state.replicas.insert("app:shop/process:web".parse()?, copies);
        shop_database(state, Some(Phase::Moving))
    });
    placing.await??;
    let rotated = finish(&checkout, requested).await?;
    assert_eq!((rotated.phase, checkout.state().await?.replicas), (ended, BTreeMap::new()), "a login ended while a copy held it");
    Ok(())
}

// --- [MACHINES]

#[rstest]
#[case::to_the_next_logins(Requested::default(), Phase::Complete, Phase::Retiring)]
#[case::back_to_the_former_ones(withdrawing(), Phase::Withdrawn, Phase::Withdrawing)]
#[tokio::test]
async fn a_rotation_leaves_each_server_the_logins_it_may_know_beside_lost_machines(
    #[case] requested: Requested,
    #[case] ended: Phase,
    #[case] waiting: Phase,
    #[values(Phase::Issuing, Phase::Moving)] reached: Phase,
    #[values(&[], &["api"], &["web"], &MACHINES)] staying: &[&str],
) -> Outcome {
    let checkout = servers().await?;
    let (open, unreached) = rotate(&checkout, requesting(SERVERS.map(|(server, _)| format!("instance:{server}")))?).await?;
    assert_eq!((open.phase, unreached.is_some()), (Phase::Issuing, true), "nobody reaches either machine: {open}");
    let issued = checkout.state().await?.services.instances;
    let losing = checkout.update(|state| -> Outcome {
        let logins = state.services.instances.values_mut().flat_map(|server| server.logins.values_mut().chain(&mut server.administrator));
        logins.filter_map(|login| login.next.as_mut()).for_each(|next| next.phase = reached);
        let request = state.records.get_mut(&Address::from(Segment::Release)).and_then(Record::open_mut).ok_or("no rotation is open")?;
        request.receipt = Some(Receipt::Rotation(PhaseProgress { phase: reached, addresses: open.addresses, .. }));
        MACHINES.iter().for_each(|machine| state.place(&Address::from(&literal!(Id<Machine>, machine)).operation(), lost(MachineStage::Fencing)));
        Ok(())
    });
    losing.await??;
    rotate(&checkout, requested).await?;
    let checkout = checkout.beside(document(&tools(staying))?)?;
    let (rotated, _) = rotate(&checkout, Requested { id: Some(open.id), ..Requested::default() }).await?;

    let is_unheard = (ended, reached) == (Phase::Complete, Phase::Issuing);
    let phase = if is_unheard || staying.is_empty() { ended } else { waiting };
    let kept = SERVERS.iter().filter(|(_, on)| is_unheard && on.is_some()).map(|(server, _)| format!("instance:{server}/runtime"));
    assert_eq!((rotated.phase, rotated.unsupported.keys().map(ToString::to_string).collect::<Vec<_>>()), (phase, kept.collect()), "servers that never heard of their next logins");
    let left = iter::zip(SERVERS, issued).map(|((_, on), (name, server))| {
        let (is_former, is_known) = (ended == Phase::Withdrawn || is_unheard && on.is_some(), !is_unheard && on.is_some_and(|machine| staying.contains(&machine)));
        let settled = |login: Login| match login.next {
            Some(next) if is_known => Login { next: Some(Renewal { phase, ..next }), ..login },
            Some(next) if !is_former => Login { credential: next.credential, generation: Some(next.generation), next: None, ..login },
            Some(_) | None => Login { next: None, ..login },
        };
        let logins = server.logins.into_iter().map(|(role, login)| (role, settled(login))).collect();
        (name, Instance { administrator: server.administrator.map(settled), logins, ..server })
    });
    assert_eq!(checkout.state().await?.services.instances, left.collect(), "one login where the rotation has ended, and both where a lost machine that stays may know either");

    let following = rotate(&checkout, requesting(["instance:cache"])?).await;
    let drawn = checkout.state().await?.services.instances.values().find_map(|server| server.logins.get("pages")?.generation);
    let is_drawn = following.as_ref().is_ok_and(|(next, _)| next.id != open.id && drawn == Some(next.id));
    assert_eq!((is_refused(&following, "production"), is_drawn), (phase == waiting, phase == ended), "the next rotation waits for this one, or draws logins of its own: {following:?}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_needs_the_machine_whose_relay_signs_in_to_a_server_elsewhere_and_no_other_silent_one() -> Outcome {
    let checkout = servers().await?.beside(document(&tools(&["api", "spare", "web"]))?)?;
    let path = json!({ "route": { "through": null, "carrier": { "type": "internet" }, "to": null, "from": null }, "admission": "open", "endpoints": {} });
    let paths = json!({ "machine:api/daemon:outbox-relay": { "machine:api": [{ "instance:ledger": path }] } });
    let relaying = serde_path_to_error::deserialize::<_, Snapshot>(json!({ "paths": paths }))?;
    let recording = checkout.update(|state| {
        let Snapshot { hosts, services, .. } = mem::replace(state, relaying);
        (state.hosts, state.services) = (hosts, services);
    });
    recording.await?;
    let requested = requesting(["instance:ledger"])?;
    let planned = checkout.operate("rotate", async |operator| operator.rotation(requested).await).await;
    let refusal = planned.as_ref().err().and_then(|refusal| refusal.find::<PartialPlan>()).ok_or_else(|| format!("no plan asked the machines for their services: {planned:?}"))?;
    let silent = refusal.0.unresolved().filter_map(|cause| Some(cause.site()?.subject.try_as_declared()?.root().clone())).collect::<BTreeSet<_>>();
    assert_eq!(silent, MACHINES.map(|machine| Segment::Machine(literal!(Name, machine))).into(), "the relay on `api` holds a login that ends with this rotation, and nothing on `spare` does");
    Ok(())
}

#[rstest]
#[case::that_is_lost(MachineStage::Fencing)]
#[case::whose_successor_is_ordered(MachineStage::Replacing { former: object::<Machine>(None, "web-1"), successor: None })]
#[case::whose_archives_return(MachineStage::Returning { since: Timestamp::UNIX_EPOCH, down: BTreeMap::new(), running: BTreeSet::new() })]
fn a_machine_keeps_its_credentials_beside_a_silent_one_and_a_plan_alone_names_keys_that_clients_change(#[case] stage: MachineStage) -> Outcome {
    let production = environment("production").machines([machine("data", ssh("127.0.0.1").port(1)), machine("web", ssh("127.0.0.1").port(2))]);
    let checkout = Checkout::declaring(&backend("tools").environments(production))?;
    let [data, web, cache, authority] = ["machine:data", "machine:web", "instance:cache/runtime", "ingress/certificate"].try_map(str::parse::<Address>)?;
    let (client, tailnet) = (web.child(Segment::Mesh(Uuid::nil())), Mesh::Tailscale(Tailnet { tailnet: "example.org".parse()?, .. }));
    let member = ObjectReference::new::<Peer>(Identity { id: "web".to_owned(), immutable: "web".to_owned() }, Some(Uuid::nil()));
    let addresses = nebts![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))];
    let membership = Membership { member, name: "web".to_owned(), interface: "mesh".to_owned(), addresses, ranges: BTreeSet::new() };
    let registered = account(AccountKey::generate()?)?;
    let kept = BTreeSet::from([data, web.clone(), cache.clone(), authority.clone()]);
    let named = &kept | &BTreeSet::from([client.clone()]);
    let rotating = async || -> Outcome {
        let recording = checkout.update(|state| {
            state.hosts.extend(["data", "web"].map(|machine| (literal!(Id<Machine>, machine), HOST_KEY.to_owned())));
            state.place(&client, Request::completed(MembershipRequest { mesh: tailnet, .. }, JoinedMesh { request: Uuid::nil(), membership }));
            state.place(&web.operation(), lost(stage));
            state.place(&authority, registered);
            record_server(state, "cache", Some("data"), Engine::KeyValue(zirbana_valkey::Engine::Valkey), &[]).map(drop)
        });
        recording.await??;
        let planned = checkout.operate("rotate", async |operator| operator.rotation(Requested::default()).await).await?;
        assert_eq!((planned.addresses, planned.unsupported.into_keys().collect()), (BTreeSet::new(), named));
        let rotated = finish(&checkout, Requested::default()).await?;
        assert_eq!((rotated.phase, rotated.addresses, rotated.unsupported.into_keys().collect()), (Phase::Complete, BTreeSet::new(), kept));
        let alone = finish(&checkout, requesting(["instance:cache/runtime"])?).await?;
        assert_eq!((alone.phase, alone.unsupported.into_keys().collect::<Vec<_>>()), (Phase::Complete, vec![cache]), "nobody knew of the silence before that server was asked for");
        Ok(())
    };
    let login = key(1).to_openssh(LineEnding::LF)?;
    temp_env::with_var("ZIRBANA_MACHINE_DATA_KEY", Some(login.as_str()), || runtime()?.block_on(rotating()))
}

// --- [ACCOUNTS]

#[rstest]
#[case::which_may_know_the_next_one(&[], |[former, _]: [AccountKey; 2]| former, Phase::Retiring, Some(FailureClass::Refused))]
#[case::which_may_know_the_next_one_beside_a_lost_machine(&["web"], |[former, _]: [AccountKey; 2]| former, Phase::Retiring, None)]
#[case::once_the_state_has_the_next_one(&[], |[_, next]: [AccountKey; 2]| next, Phase::Complete, None)]
#[tokio::test]
async fn an_account_keeps_its_key_while_its_authority_does_not_answer_and_holds_up_other_work_alone(
    #[case] awaited: &[&str],
    #[case] known: fn([AccountKey; 2]) -> AccountKey,
    #[case] ended: Phase,
    #[case] other_work: Option<FailureClass>,
) -> Outcome {
    let (checkout, authority) = (Checkout::declaring(&tools(&["web"]))?, "ingress/certificate".parse::<Address>()?);
    let (former, next) = (AccountKey::generate()?, AccountKey::generate()?);
    let mut replaced = ReplacedCredentials::default();
    replaced.account_key = Some(next.clone());
    let known = known([former, next]);
    let registered = account(known.clone())?;
    checkout.update(|state| state.place(&authority, registered)).await?;
    let unsupported = BTreeMap::from([("machine:web".parse::<Address>()?, "the former login is shared".to_owned())]);
    let awaited = awaited.iter().map(|machine| literal!(Id<Machine>, machine)).collect();
    open(&checkout, PhaseProgress { phase: Phase::Retiring, awaited, unsupported: unsupported.clone(), .. }, replaced).await?;
    for requested in [requesting(["machine:api"])?, withdrawing()] {
        let refused = rotate(&checkout, requested).await;
        assert!(is_refused(&refused, "production"), "former credentials end already, so nothing replaces this rotation or takes it back: {refused:?}");
    }

    let (rotated, failure) = rotate(&checkout, Requested::default()).await?;
    let state = checkout.state().await?;
    let secrets = state.record(&authority).and_then(|record| record.secrets_of::<AuthorityAccount>());
    assert_eq!((rotated.id, rotated.phase, rotated.unsupported, secrets), (ROTATION, ended, unsupported, Some(&known)), "{failure:?}");
    let reindexing = checkout.operate("reindex", async |operator| operator.rebuild_indexes(None).await).await;
    assert_eq!(reindexing.err().map(|failure| failure.class()), other_work);
    Ok(())
}
